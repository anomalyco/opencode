//! OpenCode Zen / Go inference provider ([`OpenCode`]).

use crate::protocols::{anthropic_messages, mistral_chat, openai_chat};
#[cfg(feature = "google")]
use crate::protocols::{gemini, google_interactions};
use crate::provider::{AuthSource, Provider};

pub(crate) const DEFAULT_CHAT_BASE_URL: &str = "https://opencode.ai/inference/openai/v1";
pub(crate) const DEFAULT_MESSAGES_BASE_URL: &str = "https://opencode.ai/inference/anthropic/v1";
pub(crate) const DEFAULT_GOOGLE_BASE_URL: &str = "https://opencode.ai/inference/google/v1beta";
#[cfg(any(feature = "image", feature = "video"))]
pub(crate) const DEFAULT_XAI_BASE_URL: &str = "https://opencode.ai/inference/xai/v1";
#[cfg(any(feature = "image", feature = "video"))]
pub(crate) const DEFAULT_OPENROUTER_BASE_URL: &str =
    "https://opencode.ai/inference/openrouter/api/v1";
#[cfg(feature = "image")]
pub(crate) const DEFAULT_MINIMAX_IMAGE_BASE_URL: &str = "https://opencode.ai/inference/minimax/v1";
#[cfg(feature = "video")]
pub(crate) const DEFAULT_MINIMAX_VIDEO_BASE_URL: &str = "https://opencode.ai/inference/minimax";
#[cfg(feature = "video")]
pub(crate) const DEFAULT_BYTEPLUS_VIDEO_BASE_URL: &str =
    "https://opencode.ai/inference/byteplus/api/v3";
#[cfg(feature = "video")]
pub(crate) const DEFAULT_META_BASE_URL: &str = "https://opencode.ai/inference/meta/v1";
#[cfg(feature = "decision")]
pub(crate) const DEFAULT_SYSTEM_ONE_BASE_URL: &str = "https://opencode.ai/inference/systemone/v1";

define_provider_handle! {
    /// Typed OpenCode Zen / Go inference provider handle.
    pub struct OpenCode;
}
impl_provider_default_from_env!(OpenCode);
impl_provider_language!(OpenCode);
impl_provider_named_api!(
    OpenCode,
    chat,
    crate::api::ApiKind::Language,
    "chat-completions",
    "Build an OpenCode Chat Completions model."
);
impl_provider_named_api!(
    OpenCode,
    messages,
    crate::api::ApiKind::Language,
    "messages",
    "Build an OpenCode Anthropic Messages model."
);
impl_provider_named_api!(
    OpenCode,
    responses,
    crate::api::ApiKind::Language,
    "responses",
    "Build an OpenCode OpenAI Responses model.",
    cfg = "openai-responses"
);
impl_provider_named_api!(
    OpenCode,
    gemini,
    crate::api::ApiKind::Language,
    "generate-content",
    "Build an OpenCode Gemini GenerateContent model.",
    cfg = "google"
);
impl_provider_named_api!(
    OpenCode,
    interactions,
    crate::api::ApiKind::Language,
    "interactions",
    "Build an OpenCode Google Interactions model.",
    cfg = "google"
);
impl_provider_image!(OpenCode);
impl_provider_video!(OpenCode);
impl_provider_embedding!(OpenCode);
impl_provider_decision!(OpenCode);
impl_provider_transcription!(OpenCode);
impl_provider_speech!(OpenCode);

impl OpenCode {
    /// Build the OpenCode provider reading `OPENCODE_API_KEY` lazily on each request.
    pub fn from_env() -> Self {
        let mut builder = Provider::builder("opencode")
            .auth(AuthSource::bearer_env(["OPENCODE_API_KEY"]))
            .api(openai_chat::compatible_api().with(|o| {
                o.base_url = Some(DEFAULT_CHAT_BASE_URL.to_owned());
            }))
            .api(anthropic_messages::api().with(|o| {
                o.base_url = Some(DEFAULT_MESSAGES_BASE_URL.to_owned());
                o.auth = Some(AuthSource::header_env("x-api-key", ["OPENCODE_API_KEY"]));
                o.metadata_key = Some("anthropic".to_owned());
            }))
            .api(mistral_chat::api().with(|o| {
                o.base_url = Some(DEFAULT_CHAT_BASE_URL.to_owned());
                o.metadata_key = Some("mistral".to_owned());
            }));
        #[cfg(feature = "google")]
        {
            builder = builder
                .api(gemini::api().with(|o| {
                    o.base_url = Some(DEFAULT_GOOGLE_BASE_URL.to_owned());
                    o.auth = Some(AuthSource::header_env(
                        "x-goog-api-key",
                        ["OPENCODE_API_KEY"],
                    ));
                    o.metadata_key = Some("google".to_owned());
                }))
                .api(google_interactions::api().with(|o| {
                    o.base_url = Some(DEFAULT_GOOGLE_BASE_URL.to_owned());
                    o.auth = Some(AuthSource::header_env(
                        "x-goog-api-key",
                        ["OPENCODE_API_KEY"],
                    ));
                    o.metadata_key = Some("google".to_owned());
                }));
        }
        #[cfg(feature = "openai-responses")]
        {
            builder = builder.api(crate::protocols::openai_responses::api().with(|o| {
                o.base_url = Some(DEFAULT_CHAT_BASE_URL.to_owned());
                o.metadata_key = Some("openai".to_owned());
                o.native_defaults_fn = Some(std::sync::Arc::new(
                    crate::protocols::shared::openai_responses_default_options,
                ));
            }));
        }
        #[cfg(feature = "embedding")]
        {
            builder = builder.api(crate::protocols::openai_embeddings::api().with(|o| {
                o.base_url = Some(DEFAULT_CHAT_BASE_URL.to_owned());
            }));
        }
        #[cfg(feature = "decision")]
        {
            builder = builder
                .api(crate::protocols::system_one::api().with(|o| {
                    o.base_url = Some(DEFAULT_SYSTEM_ONE_BASE_URL.to_owned());
                    o.headers
                        .insert("typesafe-danger-zone-images".into(), "true".into());
                }))
                .api(crate::protocols::openai_decisions::api().with(|o| {
                    o.base_url = Some(DEFAULT_CHAT_BASE_URL.to_owned());
                }));
        }
        #[cfg(feature = "transcription")]
        {
            builder = builder.api(crate::protocols::openai_transcription::api().with(|o| {
                o.base_url = Some(DEFAULT_CHAT_BASE_URL.to_owned());
            }));
        }
        // Every speech model, whoever makes it, speaks OpenAI's speech API at OpenCode's inference, which also takes a
        // `language` that OpenAI's own rejects.
        #[cfg(feature = "speech")]
        {
            builder = builder.api(
                crate::protocols::openai_speech::api_with_language().with(|o| {
                    o.base_url = Some(DEFAULT_CHAT_BASE_URL.to_owned());
                }),
            );
        }
        #[cfg(feature = "image")]
        {
            builder = builder
                .api(crate::protocols::openai_images::api().with(|o| {
                    o.base_url = Some(DEFAULT_CHAT_BASE_URL.to_owned());
                }))
                .api(crate::protocols::google_images::api().with(|o| {
                    o.base_url = Some(DEFAULT_GOOGLE_BASE_URL.to_owned());
                    o.auth = Some(AuthSource::header_env(
                        "x-goog-api-key",
                        ["OPENCODE_API_KEY"],
                    ));
                }))
                .api(
                    crate::protocols::google_interactions_images::api().with(|o| {
                        o.base_url = Some(DEFAULT_GOOGLE_BASE_URL.to_owned());
                        o.auth = Some(AuthSource::header_env(
                            "x-goog-api-key",
                            ["OPENCODE_API_KEY"],
                        ));
                        o.metadata_key = Some("google".to_owned());
                    }),
                )
                .api(crate::protocols::xai_images::api().with(|o| {
                    o.base_url = Some(DEFAULT_XAI_BASE_URL.to_owned());
                }))
                .api(
                    crate::api::Api::image(
                        "openrouter-images",
                        std::sync::Arc::new(
                            crate::protocols::openai_images::OpenAiImagesProtocol::variant(
                                Some(std::sync::Arc::new(
                                    crate::protocols::openai_images::openrouter_sizing,
                                )),
                                crate::protocols::openai_images::OpenAiImageInput::References,
                                crate::protocols::openai_images::OpenAiImageField::ImageArray,
                            ),
                        ),
                    )
                    .with(|o| {
                        o.base_url = Some(DEFAULT_OPENROUTER_BASE_URL.to_owned());
                    }),
                )
                .api(
                    crate::api::Api::image(
                        "minimax-openai-images",
                        std::sync::Arc::new(
                            crate::protocols::openai_images::OpenAiImagesProtocol::default(),
                        ),
                    )
                    .with(|o| {
                        o.base_url = Some(DEFAULT_MINIMAX_IMAGE_BASE_URL.to_owned());
                    }),
                );
        }
        #[cfg(feature = "video")]
        {
            builder = builder
                .api(
                    crate::protocols::google_interactions_video::api().with(|o| {
                        o.base_url = Some(DEFAULT_GOOGLE_BASE_URL.to_owned());
                        o.auth = Some(AuthSource::header_env(
                            "x-goog-api-key",
                            ["OPENCODE_API_KEY"],
                        ));
                    }),
                )
                .api(crate::protocols::xai_video::api().with(|o| {
                    o.base_url = Some(DEFAULT_XAI_BASE_URL.to_owned());
                }))
                .api(crate::protocols::minimax_video::api().with(|o| {
                    o.base_url = Some(DEFAULT_MINIMAX_VIDEO_BASE_URL.to_owned());
                }))
                .api(crate::protocols::seedance_video::api().with(|o| {
                    o.base_url = Some(DEFAULT_BYTEPLUS_VIDEO_BASE_URL.to_owned());
                }))
                .api(crate::protocols::meta_video::api().with(|o| {
                    o.base_url = Some(DEFAULT_META_BASE_URL.to_owned());
                }))
                .api(crate::protocols::openrouter_video::api().with(|o| {
                    o.base_url = Some(DEFAULT_OPENROUTER_BASE_URL.to_owned());
                }));
        }
        #[cfg(feature = "catalog")]
        {
            builder = builder.catalog(crate::catalog::opencode());
        }
        Self::from_provider(builder.build_builtin())
    }
}
