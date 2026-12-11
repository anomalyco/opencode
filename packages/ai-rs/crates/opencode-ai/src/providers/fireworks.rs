//! Fireworks AI inference provider (`fireworks::provider()`).

use std::sync::LazyLock;

use crate::protocols::openai_chat;
use crate::provider::{AuthSource, Provider};
use crate::schema::options::Capabilities;

pub const DEFAULT_BASE_URL: &str = "https://api.fireworks.ai/inference/v1";

/// Build the Fireworks provider reading `FIREWORKS_API_KEY` lazily on each request.
static PROVIDER: LazyLock<Provider> = LazyLock::new(|| {
    Provider::builder("fireworks")
        .base_url(DEFAULT_BASE_URL)
        .auth(AuthSource::bearer_env(["FIREWORKS_API_KEY"]))
        .api(openai_chat::api().with(|o| {
            o.capabilities = Capabilities {
                affinity: Some(true),
                ..Capabilities::default()
            };
        }))
        .build()
        .expect("fireworks provider definition is valid")
});

pub fn provider() -> Provider {
    PROVIDER.clone()
}
