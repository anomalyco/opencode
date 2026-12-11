//! Mistral inference provider (`mistral::provider()`).

use std::sync::LazyLock;

use crate::protocols::mistral_chat;
use crate::provider::{AuthSource, Provider};

pub const DEFAULT_BASE_URL: &str = mistral_chat::DEFAULT_BASE_URL;

/// Build the Mistral provider reading `MISTRAL_API_KEY` lazily on each request.
static PROVIDER: LazyLock<Provider> = LazyLock::new(|| {
    Provider::builder("mistral")
        .base_url(DEFAULT_BASE_URL)
        .auth(AuthSource::bearer_env(["MISTRAL_API_KEY"]))
        .api(mistral_chat::api())
        .build()
        .expect("mistral provider definition is valid")
});

pub fn provider() -> Provider {
    PROVIDER.clone()
}
