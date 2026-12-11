//! Venice AI inference provider (`venice::provider()`).
//!
//! Serves Venice Chat Completions (`"chat-completions"`) as default and stateless Open Responses
//! (`"responses"`) via `provider.model_with(id, ModelDefinition::api("responses"))`.

use std::sync::LazyLock;

use crate::protocols::{open_responses, venice_chat};
use crate::provider::{AuthSource, Provider};

pub const DEFAULT_BASE_URL: &str = "https://api.venice.ai/api/v1";

/// Build the Venice provider reading `VENICE_API_KEY` lazily on each request.
static PROVIDER: LazyLock<Provider> = LazyLock::new(|| {
    Provider::builder("venice")
        .base_url(DEFAULT_BASE_URL)
        .auth(AuthSource::bearer_env(["VENICE_API_KEY"]))
        .api(venice_chat::api().with(|o| {
            o.compatibility = venice_chat::default_compatibility();
        }))
        .api(open_responses::api().with(|o| {
            o.native_defaults = open_responses::stateless_responses();
        }))
        .build()
        .expect("venice provider definition is valid")
});

pub fn provider() -> Provider {
    PROVIDER.clone()
}
