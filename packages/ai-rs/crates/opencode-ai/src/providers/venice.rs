//! Venice AI inference provider (`venice::provider()`).
//!
//! Serves Venice Chat Completions (`"chat-completions"`) as default and stateless Open Responses
//! (`"responses"`) via `provider.model_with(id, ModelDefinition::api("responses"))`.

use std::sync::LazyLock;

use crate::protocols::{open_responses, venice_chat};
use crate::provider::{AuthSource, Provider};
pub use crate::schema::provider_options::VeniceOptions;

pub(crate) const DEFAULT_BASE_URL: &str = "https://api.venice.ai/api/v1";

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
        .build_builtin()
});

define_provider_handle! {
    /// Typed Venice AI provider handle serving Venice Chat Completions and Open Responses.
    pub struct Venice;
}
impl_provider_default_from_env!(Venice);
impl_provider_language!(Venice);
impl_provider_named_api!(
    Venice,
    chat,
    crate::api::ApiKind::Language,
    "chat-completions",
    "Build a Venice Chat Completions model."
);
impl_provider_named_api!(
    Venice,
    responses,
    crate::api::ApiKind::Language,
    "responses",
    "Build a Venice stateless Open Responses model."
);

impl Venice {
    /// Build the Venice provider reading `VENICE_API_KEY` lazily on each request.
    pub fn from_env() -> Self {
        Self::from_provider(PROVIDER.clone())
    }
}
