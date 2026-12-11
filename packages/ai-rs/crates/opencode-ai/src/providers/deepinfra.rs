//! DeepInfra inference provider (`deepinfra::provider()`).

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
    pb.build_builtin()
});

/// Build the DeepInfra provider reading `DEEPINFRA_API_KEY` lazily on each request.
///
/// Calling `.base_url(...)` automatically appends `/openai` when absent, matching `@opencode/ai`.
pub fn provider() -> Provider {
    PROVIDER.clone()
}
