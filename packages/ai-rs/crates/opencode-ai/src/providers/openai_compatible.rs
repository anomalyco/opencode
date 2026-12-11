//! OpenAI-compatible provider (`openai_compatible::provider(base_url)`).

use crate::protocols::openai_chat;
use crate::provider::{AuthSource, Provider};

/// Build a configurable OpenAI-compatible provider targeting `base_url`.
///
/// Defaults to `provider_id = "openai-compatible"` and keyless auth until `.api_key(...)`
/// is set. Use [`provider_with_id`] to bind a custom diagnostic/metadata id.
pub fn provider(base_url: impl Into<String>) -> Provider {
    provider_with_id("openai-compatible", base_url)
}

/// Build an OpenAI-compatible provider with an explicit provider/metadata ID.
pub fn provider_with_id(id: impl Into<String>, base_url: impl Into<String>) -> Provider {
    let mut builder = Provider::builder(id)
        .base_url(base_url)
        .auth(AuthSource::None)
        .api(openai_chat::api());
    #[cfg(feature = "embedding")]
    {
        builder = builder.api(crate::protocols::openai_embeddings::api());
    }
    #[cfg(feature = "decision")]
    {
        builder = builder.api(crate::protocols::system_one::api().with(|o| {
            o.compatibility.media_input = Some(crate::schema::options::MediaInput::Root);
        }));
    }
    builder
        .build()
        .expect("openai-compatible provider definition is valid")
}
