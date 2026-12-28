//! Cohere inference provider ([`Cohere`]).
//!
//! Serves Cohere's native v2 Chat API (`"cohere-chat"`) as default and its OpenAI-compatible
//! endpoint (`"chat-completions"` at `https://api.cohere.ai/compatibility/v1`) via
//! [`Cohere::chat`].

use std::sync::LazyLock;

use crate::api::ApiKind;
use crate::protocols::{cohere_chat, openai_chat};
use crate::provider::{AuthSource, Provider};
use crate::schema::options::{Capabilities, Compatibility, MaxTokensField};
pub use crate::schema::provider_options::{CohereOptions, CohereThinking};

pub(crate) const DEFAULT_BASE_URL: &str = cohere_chat::DEFAULT_BASE_URL;
pub(crate) const COMPATIBILITY_BASE_URL: &str = "https://api.cohere.ai/compatibility/v1";

static PROVIDER: LazyLock<Provider> = LazyLock::new(|| {
    let mut pb = Provider::builder("cohere")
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
        }));
    #[cfg(feature = "embedding")]
    {
        pb = pb.api(crate::protocols::openai_embeddings::api().with(|o| {
            o.base_url = Some(COMPATIBILITY_BASE_URL.to_owned());
        }));
    }
    #[cfg(feature = "catalog")]
    {
        pb = pb.catalog(crate::catalog::cohere().clone());
    }
    pb.build_builtin()
});

define_provider_handle! {
    /// Typed Cohere provider handle serving Cohere v2 Chat, OpenAI-compatible Chat Completions,
    /// and embeddings.
    pub struct Cohere;
}
impl_provider_default_from_env!(Cohere);
impl_provider_language!(Cohere);
impl_provider_named_api!(
    Cohere,
    cohere_chat,
    ApiKind::Language,
    "cohere-chat",
    "Build a Cohere v2 Chat model."
);
impl_provider_named_api!(
    Cohere,
    chat,
    ApiKind::Language,
    "chat-completions",
    "Build a Cohere OpenAI-compatible Chat Completions model."
);
impl_provider_embedding!(Cohere);

impl Cohere {
    /// Build the Cohere provider reading `COHERE_API_KEY` lazily on each request.
    pub fn from_env() -> Self {
        Self::from_provider(PROVIDER.clone())
    }
}
