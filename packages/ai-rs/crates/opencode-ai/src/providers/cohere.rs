//! Cohere inference provider (`cohere::provider()`).
//!
//! Serves Cohere's native v2 Chat API (`"cohere-chat"`) as default and its OpenAI-compatible
//! endpoint (`"chat-completions"` at `https://api.cohere.ai/compatibility/v1`) via
//! `provider.model_with(id, ModelDefinition::api("chat-completions"))`.

use std::sync::LazyLock;

use crate::protocols::{cohere_chat, openai_chat};
use crate::provider::{AuthSource, Provider};
use crate::schema::options::{Capabilities, Compatibility, MaxTokensField};

pub const DEFAULT_BASE_URL: &str = cohere_chat::DEFAULT_BASE_URL;
pub const COMPATIBILITY_BASE_URL: &str = "https://api.cohere.ai/compatibility/v1";

/// Build the Cohere provider reading `COHERE_API_KEY` lazily on each request.
static PROVIDER: LazyLock<Provider> = LazyLock::new(|| {
    Provider::builder("cohere")
        .base_url(DEFAULT_BASE_URL)
        .auth(AuthSource::bearer_env(["COHERE_API_KEY"]))
        .api(cohere_chat::api())
        .api(openai_chat::api().with(|o| {
            o.base_url = Some(COMPATIBILITY_BASE_URL.to_owned());
            o.compatibility = Compatibility {
                max_tokens_field: Some(MaxTokensField::MaxTokens),
                reasoning_field: Some("reasoning_content".into()),
                ..Compatibility::default()
            };
            o.capabilities = Capabilities {
                strict_tools: Some(false),
                ..Capabilities::default()
            };
        }))
        .build()
        .expect("cohere provider definition is valid")
});

pub fn provider() -> Provider {
    PROVIDER.clone()
}
