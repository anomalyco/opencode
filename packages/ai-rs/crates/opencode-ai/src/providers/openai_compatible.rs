//! OpenAI-compatible provider ([`OpenAiCompatible`]).
//!
//! Serves Chat Completions (`"chat-completions"`) as the default language API and
//! Open Responses (`"responses"`, stateless with encrypted reasoning included) via
//! [`OpenAiCompatible::responses`].

use crate::api::ApiKind;
use crate::protocols::{open_responses, openai_chat};
use crate::provider::{AuthSource, Provider};
#[cfg(feature = "image")]
use crate::provider::{Model, ModelDefinition};
pub use crate::schema::provider_options::OpenAiChatOptions;

define_provider_handle! {
    /// Typed OpenAI-compatible provider handle serving Chat Completions, stateless Open Responses,
    /// embeddings, decisions, images, speech, and transcription.
    pub struct OpenAiCompatible;
}
impl_provider_language!(OpenAiCompatible);
impl_provider_named_api!(
    OpenAiCompatible,
    chat,
    ApiKind::Language,
    "chat-completions",
    "Build an OpenAI-compatible Chat Completions model."
);
impl_provider_named_api!(
    OpenAiCompatible,
    responses,
    ApiKind::Language,
    "responses",
    "Build an OpenAI-compatible stateless Open Responses model."
);
impl_provider_embedding!(OpenAiCompatible);
impl_provider_decision!(OpenAiCompatible);
impl_provider_speech!(OpenAiCompatible);
impl_provider_transcription!(OpenAiCompatible);

impl OpenAiCompatible {
    /// Build a configurable OpenAI-compatible provider targeting `base_url`.
    ///
    /// Defaults to `provider_id = "openai-compatible"` and keyless auth until `.api_key(...)`
    /// is set. Use [`Self::with_id`] to bind a custom diagnostic/metadata id.
    pub fn new(base_url: impl Into<String>) -> Self {
        Self::with_id("openai-compatible", base_url)
    }

    /// Build an OpenAI-compatible provider with an explicit provider/metadata ID.
    pub fn with_id(
        id: impl Into<crate::schema::ids::ProviderId>,
        base_url: impl Into<String>,
    ) -> Self {
        let mut builder = Provider::builder(id)
            .base_url(base_url)
            .auth(AuthSource::None)
            .api(openai_chat::compatible_api())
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
        Self::from_provider(builder.build_builtin())
    }

    /// Build an OpenAI-compatible image [`Model`] with `response_format: "b64_json"` defaulted
    /// for non-GPT-Image hosts (matching `providers/openai-compatible/images.ts`).
    #[cfg(feature = "image")]
    pub fn image(&self, model_id: impl Into<crate::schema::ids::ModelId>) -> Model {
        let id = model_id.into();
        let mut def = ModelDefinition::api("openai-images");
        if !id.as_str().contains("gpt-image") && !id.as_str().contains("chatgpt-image") {
            def.native_defaults.insert(
                "response_format".into(),
                serde_json::Value::String("b64_json".into()),
            );
        }
        self.inner.expect_model_for_kind(
            ApiKind::Image,
            id,
            def,
            "openai-compatible serves openai-images",
        )
    }

    /// Build an OpenAI-compatible image [`Model`] with explicit overrides.
    #[cfg(feature = "image")]
    pub fn image_with(
        &self,
        model_id: impl Into<crate::schema::ids::ModelId>,
        definition: ModelDefinition,
    ) -> crate::error::Result<Model> {
        self.inner.try_image_with(model_id, definition)
    }
}
