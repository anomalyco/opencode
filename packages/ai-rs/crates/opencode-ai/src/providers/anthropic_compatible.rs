//! Anthropic-compatible Messages provider ([`AnthropicCompatible`]).
//!
//! Authenticates with `x-api-key` when `.api_key(...)` is set, `Authorization: Bearer` when
//! `.auth(AuthSource::bearer(...))` is set, or sends no auth header after `.no_auth()`.

use crate::api::ApiKind;
use crate::protocols::anthropic_messages;
use crate::provider::{AuthSource, Provider};

pub use crate::protocols::anthropic_messages::{
    AnthropicCacheControl, AnthropicContainer, AnthropicMetadata, AnthropicOptions,
    AnthropicThinking, ContextManagement, ContextManagementEdit, ContextManagementTrigger,
    JsonOutputFormat, OutputConfig, ThinkingBlockBinding,
};

define_provider_handle! {
    /// Typed Anthropic-compatible provider handle serving Anthropic Messages.
    pub struct AnthropicCompatible;
}
impl_provider_language!(AnthropicCompatible);
impl_provider_named_api!(
    AnthropicCompatible,
    messages,
    ApiKind::Language,
    "messages",
    "Build an Anthropic Messages model."
);

impl AnthropicCompatible {
    /// Build a configurable Anthropic-compatible provider targeting `base_url`.
    ///
    /// Defaults to `provider_id = "anthropic-compatible"`. Use [`Self::with_id`] to bind a
    /// custom diagnostic/metadata id.
    pub fn new(base_url: impl Into<String>) -> Self {
        Self::with_id("anthropic-compatible", base_url)
    }

    /// Build an Anthropic-compatible provider with an explicit provider/metadata ID.
    pub fn with_id(
        id: impl Into<crate::schema::ids::ProviderId>,
        base_url: impl Into<String>,
    ) -> Self {
        Self::from_provider(
            Provider::builder(id)
                .base_url(base_url)
                .auth(AuthSource::header_env(
                    "x-api-key",
                    std::iter::empty::<String>(),
                ))
                .api(anthropic_messages::api())
                .build_builtin(),
        )
    }
}
