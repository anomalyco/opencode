//! OpenAI-compatible provider (`openai_compatible::provider(base_url)`).
//!
//! Serves Chat Completions (`"chat-completions"`) as the default language API and
//! Open Responses (`"responses"`, stateless with encrypted reasoning included) via
//! `provider.model_with(id, ModelDefinition::api("responses"))`.

use crate::protocols::{open_responses, openai_chat};
use crate::provider::{AuthSource, Provider};
#[cfg(feature = "image")]
use crate::provider::{Model, ModelDefinition};

/// Build a configurable OpenAI-compatible provider targeting `base_url`.
///
/// Defaults to `provider_id = "openai-compatible"` and keyless auth until `.api_key(...)`
/// is set. Use [`provider_with_id`] to bind a custom diagnostic/metadata id.
pub fn provider(base_url: impl Into<String>) -> Provider {
    provider_with_id("openai-compatible", base_url)
}

/// Build an OpenAI-compatible provider with an explicit provider/metadata ID.
pub fn provider_with_id(
    id: impl Into<crate::schema::ids::ProviderId>,
    base_url: impl Into<String>,
) -> Provider {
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
    #[cfg(feature = "image")]
    {
        builder = builder.api(crate::protocols::openai_images::api());
    }
    #[cfg(feature = "speech")]
    {
        builder = builder.api(crate::protocols::openai_speech::api());
    }
    #[cfg(feature = "transcription")]
    {
        builder = builder.api(crate::protocols::openai_transcription::api());
    }
    builder.build_builtin()
}

/// Build an OpenAI-compatible image [`Model`] with `response_format: "b64_json"` defaulted
/// for non-GPT-Image hosts (matching `providers/openai-compatible/images.ts`).
#[cfg(feature = "image")]
pub fn image_model(base_url: impl Into<String>, model_id: impl Into<String>) -> Model {
    let id = model_id.into();
    let mut def = ModelDefinition::api("openai-images");
    if !id.contains("gpt-image") && !id.contains("chatgpt-image") {
        def.native_defaults.insert(
            "response_format".into(),
            serde_json::Value::String("b64_json".into()),
        );
    }
    provider(base_url).expect_model_for_kind(
        crate::api::ApiKind::Image,
        id,
        def,
        "openai-compatible serves openai-images",
    )
}
