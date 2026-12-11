//! OpenAI-compatible provider (`openai_compatible::provider(base_url)`).
//!
//! Serves Chat Completions (`"chat-completions"`) as the default language API and
//! Open Responses (`"responses"`, stateless with encrypted reasoning included) via
//! `provider.model_with(id, ModelDefinition::api("responses"))`.

use crate::protocols::{open_responses, openai_chat};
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
        .api(openai_chat::api())
        .api(open_responses::api().with(|o| {
            o.native_defaults = open_responses::stateless_responses();
        }));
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
    #[cfg(feature = "speech")]
    {
        builder = builder.api(crate::protocols::openai_speech::api());
    }
    #[cfg(feature = "transcription")]
    {
        builder = builder.api(crate::protocols::openai_transcription::api());
    }
    builder
        .build()
        .expect("openai-compatible provider definition is valid")
}
