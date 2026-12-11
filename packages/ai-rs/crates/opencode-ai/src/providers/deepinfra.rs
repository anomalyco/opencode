//! DeepInfra inference provider (`deepinfra::provider()`).

use crate::protocols::openai_chat;
use crate::provider::{AuthSource, Provider};
use crate::schema::options::{Capabilities, Compatibility, MaxTokensField};

pub const DEFAULT_BASE_URL: &str = "https://api.deepinfra.com/v1/openai";

static PROVIDER: std::sync::LazyLock<Provider> =
    std::sync::LazyLock::new(|| provider_with_base_url(None));

/// Build the DeepInfra provider reading `DEEPINFRA_API_KEY` lazily on each request.
pub fn provider() -> Provider {
    PROVIDER.clone()
}

/// Build the DeepInfra provider with an optional custom `base_url` (appending `/openai` when absent).
pub fn provider_with_base_url(base_url: Option<&str>) -> Provider {
    let resolved = match base_url {
        None => DEFAULT_BASE_URL.to_owned(),
        Some(url) => {
            let trimmed = url.trim_end_matches('/');
            if trimmed.ends_with("/openai") {
                trimmed.to_owned()
            } else {
                format!("{trimmed}/openai")
            }
        }
    };
    Provider::builder("deepinfra")
        .base_url(resolved)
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
        }))
        .build()
        .expect("deepinfra provider definition is valid")
}
