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
pub use crate::schema::options::AnthropicSpeed;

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
        let mut pb = Provider::builder("anthropic")
            .base_url(anthropic_messages::DEFAULT_BASE_URL)
            .auth(AuthSource::header_env("x-api-key", ["ANTHROPIC_API_KEY"]))
            .api(anthropic_messages::api());
        #[cfg(feature = "catalog")]
        {
            pb = pb.catalog(crate::catalog::anthropic());
        }
        Self::from_provider(pb.build_builtin())
    }
}
