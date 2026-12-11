//! Fireworks AI inference provider (`fireworks::provider()`).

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
    pb.build_builtin()
});

pub fn provider() -> Provider {
    PROVIDER.clone()
}
