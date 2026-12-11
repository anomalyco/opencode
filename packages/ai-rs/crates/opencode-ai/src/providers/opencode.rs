//! OpenCode Zen / Go inference provider (`opencode::provider()`).

use crate::protocols::{anthropic_messages, openai_chat};
#[cfg(feature = "google")]
use crate::protocols::{gemini, google_interactions};
use crate::provider::{AuthSource, Provider};

pub const DEFAULT_CHAT_BASE_URL: &str = "https://opencode.ai/inference/openai/v1";
pub const DEFAULT_MESSAGES_BASE_URL: &str = "https://opencode.ai/inference/anthropic/v1";
pub const DEFAULT_GOOGLE_BASE_URL: &str = "https://opencode.ai/inference/google/v1beta";
pub const DEFAULT_XAI_BASE_URL: &str = "https://opencode.ai/inference/xai/v1";
pub const DEFAULT_MINIMAX_VIDEO_BASE_URL: &str = "https://opencode.ai/inference/minimax";
pub const DEFAULT_SYSTEM_ONE_BASE_URL: &str = "https://opencode.ai/inference/systemone/v1";

/// Build the OpenCode provider reading `OPENCODE_API_KEY` lazily on each request.
///
/// OpenCode provider serving Chat Completions, Anthropic Messages, OpenAI Responses, Gemini, and Interactions.
pub fn provider() -> Provider {
    let mut builder = Provider::builder("opencode")
        .auth(AuthSource::bearer_env(["OPENCODE_API_KEY"]))
        .api(openai_chat::api().with(|o| {
            o.base_url = Some(DEFAULT_CHAT_BASE_URL.to_owned());
        }))
        .api(anthropic_messages::api().with(|o| {
            o.base_url = Some(DEFAULT_MESSAGES_BASE_URL.to_owned());
            o.auth = Some(AuthSource::header_env("x-api-key", ["OPENCODE_API_KEY"]));
            o.metadata_key = Some("anthropic".to_owned());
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
            }));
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
            }));
    }
    #[cfg(feature = "catalog")]
    {
        builder = builder.catalog(crate::catalog::opencode().clone());
    }
    builder
        .build()
        .expect("opencode provider definition is valid")
}
