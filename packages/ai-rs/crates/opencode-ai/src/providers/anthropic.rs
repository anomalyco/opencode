//! Anthropic provider (`anthropic::provider()`).
//!
//! Authenticates with `x-api-key` (`ANTHROPIC_API_KEY` by default) or an explicit
//! `Authorization: Bearer` token via `.auth(AuthSource::bearer(...))`.

use crate::protocols::anthropic_messages;
use crate::provider::{AuthSource, Provider};

pub use crate::protocols::anthropic_messages::{
    AnthropicCacheControl, AnthropicContainer, AnthropicMetadata, AnthropicOptions,
    AnthropicThinking, ContextManagement, ContextManagementEdit, ContextManagementTrigger,
    JsonOutputFormat, OutputConfig, ThinkingBlockBinding,
};

/// Build the Anthropic provider reading `ANTHROPIC_API_KEY` lazily into `x-api-key`.
pub fn provider() -> Provider {
    Provider::builder("anthropic")
        .base_url(anthropic_messages::DEFAULT_BASE_URL)
        .auth(AuthSource::header_env("x-api-key", ["ANTHROPIC_API_KEY"]))
        .api(anthropic_messages::api())
        .build_builtin()
}
