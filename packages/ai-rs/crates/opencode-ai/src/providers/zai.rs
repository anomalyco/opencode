//! Z.AI standard API provider (`zai::provider()`).
//!
//! Port of `packages/ai/src/providers/zai.ts`.

use crate::protocols::zai_chat;
use crate::provider::{AuthSource, Model, ModelDefinition, Provider};

pub const DEFAULT_BASE_URL: &str = "https://api.z.ai/api/paas/v4";

/// Build the Z.AI standard provider reading `ZAI_API_KEY` lazily on each request.
///
/// Serves `chat-completions` (default).
pub fn provider() -> Provider {
    Provider::builder("zai")
        .auth(AuthSource::bearer_env(["ZAI_API_KEY"]))
        .api(zai_chat::api().with(|o| {
            o.base_url = Some(DEFAULT_BASE_URL.to_owned());
        }))
        .build()
        .expect("zai provider definition is valid")
}

/// Build a Chat Completions model on a Z.AI [`Provider`].
pub fn chat_model(provider: &Provider, model_id: impl Into<String>) -> Model {
    provider
        .model_with(model_id, ModelDefinition::api("chat-completions"))
        .expect("zai serves chat-completions")
}
