//! Anthropic-compatible Messages provider (`anthropic_compatible::provider(base_url)`).
//!
//! Authenticates with `x-api-key` when `.api_key(...)` is set, `Authorization: Bearer` when
//! `.auth_token(...)` is set, or sends no auth header after `.no_auth()`.

use crate::protocols::anthropic_messages;
use crate::provider::{AuthSource, Provider};

pub use crate::protocols::anthropic_messages::{
    AnthropicCacheControl, AnthropicContainer, AnthropicMetadata, AnthropicOptions,
    AnthropicThinking, ContextManagement, ContextManagementEdit, ContextManagementTrigger,
    JsonOutputFormat, OutputConfig, ThinkingBlockBinding,
};

/// Build a configurable Anthropic-compatible provider targeting `base_url`.
///
/// Defaults to `provider_id = "anthropic-compatible"`. Use [`provider_with_id`] to bind a custom
/// diagnostic/metadata id.
pub fn provider(base_url: impl Into<String>) -> Provider {
    provider_with_id("anthropic-compatible", base_url)
}

/// Build an Anthropic-compatible provider with an explicit provider/metadata ID.
pub fn provider_with_id(id: impl Into<String>, base_url: impl Into<String>) -> Provider {
    Provider::builder(id)
        .base_url(base_url)
        .auth(AuthSource::header_env(
            "x-api-key",
            std::iter::empty::<String>(),
        ))
        .api(anthropic_messages::api())
        .build()
        .expect("anthropic-compatible provider definition is valid")
}
