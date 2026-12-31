//! DigitalOcean Gradient AI inference provider ([`DigitalOcean`]).
//!
//! Serves DigitalOcean Chat Completions (`"chat-completions"` with explicit cache markers and
//! affinity) as default and stateless Open Responses (`"responses"`) via `api: "responses"`.

use std::sync::Arc;
use std::sync::LazyLock;

use serde_json::{Map, Value};

use crate::api::{Api, LanguageProtocol};
use crate::error::Result;
use crate::protocols::open_responses;
use crate::protocols::openai_chat::{self, LoweringHooks};
use crate::provider::{AuthSource, Provider};
use crate::schema::events::EventStream;
use crate::schema::options::{Capabilities, ExplicitCacheCapability};
use crate::schema::request::TextRequest;
use crate::transport::ExecutedResponse;

pub(crate) const DEFAULT_BASE_URL: &str = "https://inference.do-ai.run/v1";

struct DigitalOceanChatProtocol;

impl LanguageProtocol for DigitalOceanChatProtocol {
    fn id(&self) -> &'static str {
        "digitalocean-chat"
    }

    fn media_support(&self) -> Option<crate::MediaSupport> {
        Some(crate::MediaSupport::CHAT)
    }

    fn path(&self) -> &'static str {
        "/chat/completions"
    }

    fn encode_request(&self, request: &TextRequest) -> Result<Map<String, Value>> {
        openai_chat::encode_request_with_hooks(
            request,
            &LoweringHooks {
                enable_cache_control: true,
                ..LoweringHooks::default()
            },
        )
    }

    fn decode_stream(&self, request: &TextRequest, response: ExecutedResponse) -> EventStream {
        openai_chat::decode_chat_stream(request, response)
    }
}

/// Build the DigitalOcean provider reading `DIGITALOCEAN_ACCESS_TOKEN`,
/// `DIGITALOCEAN_API_KEY`, or `DO_INFERENCE_API_KEY` lazily on each request.
static PROVIDER: LazyLock<Provider> = LazyLock::new(|| {
    let chat_api =
        Api::language("chat-completions", Arc::new(DigitalOceanChatProtocol)).with(|o| {
            o.capabilities = Capabilities {
                affinity: Some(true),
                explicit_cache: Some(ExplicitCacheCapability::All),
                ..Capabilities::default()
            };
        });
    let responses_api = open_responses::api().with(|o| {
        o.native_defaults = open_responses::stateless_responses();
    });
    let mut pb = Provider::builder("digitalocean")
        .base_url(DEFAULT_BASE_URL)
        .auth(AuthSource::bearer_env([
            "DIGITALOCEAN_ACCESS_TOKEN",
            "DIGITALOCEAN_API_KEY",
            "DO_INFERENCE_API_KEY",
        ]))
        .api(chat_api)
        .api(responses_api);
    #[cfg(feature = "image")]
    {
        pb = pb.api(crate::protocols::openai_images::api());
    }
    #[cfg(feature = "embedding")]
    {
        pb = pb.api(crate::protocols::openai_embeddings::api());
    }
    #[cfg(feature = "decision")]
    {
        pb = pb.api(crate::protocols::system_one::api().with(|o| {
            o.headers
                .insert("typesafe-danger-zone-images".into(), "true".into());
        }));
    }
    #[cfg(feature = "catalog")]
    {
        pb = pb.catalog(crate::catalog::digitalocean());
    }
    pb.build_builtin()
});

define_provider_handle! {
    /// Typed DigitalOcean Gradient AI provider handle serving Chat Completions, Responses,
    /// images, embeddings, and decisions.
    pub struct DigitalOcean;
}
impl_provider_default_from_env!(DigitalOcean);
impl_provider_language!(DigitalOcean);
impl_provider_named_api!(
    DigitalOcean,
    chat,
    crate::api::ApiKind::Language,
    "chat-completions",
    "Build a DigitalOcean Chat Completions model."
);
impl_provider_named_api!(
    DigitalOcean,
    responses,
    crate::api::ApiKind::Language,
    "responses",
    "Build a DigitalOcean stateless Open Responses model."
);
impl_provider_image!(DigitalOcean);
impl_provider_embedding!(DigitalOcean);
impl_provider_decision!(DigitalOcean);

impl DigitalOcean {
    /// Build the DigitalOcean provider reading `DIGITALOCEAN_ACCESS_TOKEN`,
    /// `DIGITALOCEAN_API_KEY`, or `DO_INFERENCE_API_KEY` lazily on each request.
    pub fn from_env() -> Self {
        Self::from_provider(PROVIDER.clone())
    }
}
