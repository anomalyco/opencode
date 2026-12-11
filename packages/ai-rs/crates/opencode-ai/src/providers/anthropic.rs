//! Anthropic provider ([`Anthropic`]).
//!
//! Authenticates with `x-api-key` (`ANTHROPIC_API_KEY` by default) or an explicit
//! `Authorization: Bearer` token via `.auth(AuthSource::bearer(...))`.

use crate::api::ApiKind;
use crate::protocols::anthropic_messages;
use crate::provider::{AuthSource, Provider};

pub use crate::protocols::anthropic_messages::{
    AnthropicCacheControl, AnthropicContainer, AnthropicMetadata, AnthropicOptions,
    AnthropicThinking, ContextManagement, ContextManagementEdit, ContextManagementTrigger,
    JsonOutputFormat, OutputConfig, ThinkingBlockBinding,
};

define_provider_handle! {
    /// Typed Anthropic provider handle serving Anthropic Messages.
    pub struct Anthropic;
}
impl_provider_default_from_env!(Anthropic);
impl_provider_language!(Anthropic);
impl_provider_named_api!(
    Anthropic,
    messages,
    ApiKind::Language,
    "messages",
    "Build an Anthropic Messages model."
);

impl Anthropic {
    /// Build the Anthropic provider reading `ANTHROPIC_API_KEY` lazily into `x-api-key`.
    pub fn from_env() -> Self {
        #[allow(unused_mut)]
        let mut builder = Provider::builder("anthropic")
            .base_url(anthropic_messages::DEFAULT_BASE_URL)
            .auth(AuthSource::header_env("x-api-key", ["ANTHROPIC_API_KEY"]))
            .api(anthropic_messages::api());
        #[cfg(feature = "catalog")]
        {
            builder = builder.catalog(crate::catalog::anthropic().clone());
        }
        Self::from_provider(builder.build_builtin())
    }
}

#[cfg(all(test, feature = "catalog"))]
mod tests {
    use super::Anthropic;

    #[test]
    fn attaches_bundled_catalog() {
        let model = Anthropic::from_env().model("claude-haiku-4-5");
        assert!(model.limits().is_some());
        assert!(model.cost().is_some());
        assert!(model.modalities().is_some());
    }
}
