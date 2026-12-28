//! DeepInfra inference provider ([`DeepInfra`]).

use crate::protocols::openai_chat;
use crate::provider::{AuthSource, Provider};
use crate::schema::options::{Capabilities, Compatibility, MaxTokensField};

pub(crate) const DEFAULT_BASE_URL: &str = "https://api.deepinfra.com/v1/openai";

fn normalize_deepinfra_base_url(url: &str) -> String {
    let trimmed = url.trim_end_matches('/');
    if trimmed.ends_with("/openai") {
        trimmed.to_owned()
    } else {
        format!("{trimmed}/openai")
    }
}

static PROVIDER: std::sync::LazyLock<Provider> = std::sync::LazyLock::new(|| {
    let mut pb = Provider::builder("deepinfra")
        .base_url(DEFAULT_BASE_URL)
        .base_url_transform(normalize_deepinfra_base_url)
        .auth(AuthSource::bearer_env(["DEEPINFRA_API_KEY"]))
        .api(openai_chat::api().with(|o| {
            o.compatibility = Compatibility {
                max_tokens_field: Some(MaxTokensField::MaxTokens),
                reasoning_field: Some("reasoning_content".into()),
                ..Compatibility::default()
            };
            o.capabilities = Capabilities {
                affinity: Some(true),
                ..Capabilities::default()
            };
        }));
    #[cfg(feature = "embedding")]
    {
        pb = pb.api(crate::protocols::openai_embeddings::api());
    }
    #[cfg(feature = "image")]
    {
        pb = pb.api(crate::protocols::openai_images::variant(
            None,
            crate::protocols::openai_images::OpenAiImageInput::Edits,
            crate::protocols::openai_images::OpenAiImageField::Image,
        ));
    }
    #[cfg(feature = "catalog")]
    {
        pb = pb.catalog(crate::catalog::deepinfra().clone());
    }
    pb.build_builtin()
});

define_provider_handle! {
    /// Typed DeepInfra provider handle serving Chat Completions, embeddings, and images.
    ///
    /// Calling `.base_url(...)` automatically appends `/openai` when absent, matching `@opencode/ai`.
    pub struct DeepInfra;
}
impl_provider_default_from_env!(DeepInfra);
impl_provider_language!(DeepInfra);
impl_provider_embedding!(DeepInfra);
impl_provider_image!(DeepInfra);

impl DeepInfra {
    /// Build the DeepInfra provider reading `DEEPINFRA_API_KEY` lazily on each request.
    pub fn from_env() -> Self {
        Self::from_provider(PROVIDER.clone())
    }
}
