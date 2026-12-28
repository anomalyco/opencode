//! xAI inference provider ([`Xai`]).
//!
//! Serves xAI Responses (`"responses"`, stateless with encrypted reasoning) as default and
//! OpenAI-compatible Chat Completions (`"chat-completions"`, sending `x-grok-conv-id` for
//! request affinity) via `provider.model_with(id, ModelDefinition::api("chat-completions"))`.

use std::collections::BTreeMap;
use std::sync::Arc;
use std::sync::LazyLock;

use crate::protocols::{open_responses, openai_chat, xai_responses};
use crate::provider::{AuthSource, Provider};
use crate::schema::request::TextRequest;

pub(crate) const DEFAULT_BASE_URL: &str = "https://api.x.ai/v1";

#[cfg(feature = "image")]
pub use crate::protocols::xai_images::XaiImageOptions;
#[cfg(feature = "speech")]
pub use crate::protocols::xai_speech::XaiSpeechOptions;
#[cfg(feature = "video")]
pub use crate::protocols::xai_video::XaiVideoOptions;
pub use crate::schema::native_options::XaiResponsesOptions;

/// Build the xAI provider reading `XAI_API_KEY` lazily on each request.
static PROVIDER: LazyLock<Provider> = LazyLock::new(|| {
    let responses_api = xai_responses::api().with(|o| {
        o.native_defaults = open_responses::stateless_responses();
    });
    let chat_api = openai_chat::api().with(|o| {
        o.request_headers = Some(Arc::new(|request: &TextRequest| {
            let mut map = BTreeMap::new();
            if let Some(affinity) = request.affinity.as_deref().filter(|s| !s.is_empty()) {
                map.insert("x-grok-conv-id".into(), affinity.to_owned());
            }
            map
        }));
    });
    let mut pb = Provider::builder("xai")
        .base_url(DEFAULT_BASE_URL)
        .auth(AuthSource::bearer_env(["XAI_API_KEY"]))
        .api(responses_api)
        .api(chat_api);
    #[cfg(feature = "image")]
    {
        pb = pb.api(crate::protocols::xai_images::api());
    }
    #[cfg(feature = "video")]
    {
        pb = pb.api(crate::protocols::xai_video::api());
    }
    #[cfg(feature = "speech")]
    {
        pb = pb.api(crate::protocols::xai_speech::api());
    }
    #[cfg(feature = "catalog")]
    {
        pb = pb.catalog(crate::catalog::xai());
    }
    pb.build_builtin()
});

define_provider_handle! {
    /// Typed xAI provider handle serving xAI Responses, Chat Completions, images, videos, and speech.
    pub struct Xai;
}
impl_provider_default_from_env!(Xai);
impl_provider_language!(Xai);
impl_provider_named_api!(
    Xai,
    responses,
    crate::api::ApiKind::Language,
    "responses",
    "Build an xAI Responses model."
);
impl_provider_named_api!(
    Xai,
    chat,
    crate::api::ApiKind::Language,
    "chat-completions",
    "Build an xAI Chat Completions model."
);
impl_provider_image!(Xai);
impl_provider_video!(Xai);
impl_provider_speech!(Xai);

impl Xai {
    /// Build the xAI provider reading `XAI_API_KEY` lazily on each request.
    pub fn from_env() -> Self {
        Self::from_provider(PROVIDER.clone())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn chat_affinity_header_skips_empty_string() {
        let model = Xai::from_env().chat("grok-3");
        let header_fn = model
            .api()
            .overrides
            .request_headers
            .as_ref()
            .expect("xai chat sets request_headers");

        let mut req = TextRequest::prompt(model.clone(), "hi");
        req.affinity = Some(String::new());
        assert!(header_fn(&req).is_empty());

        req.affinity = Some("conv-1".to_owned());
        assert_eq!(
            header_fn(&req).get("x-grok-conv-id").map(String::as_str),
            Some("conv-1")
        );
    }
}
