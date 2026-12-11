//! Z.AI Coding Plan provider (`zai_coding_plan::provider()`).
//!
//! Port of `packages/ai/src/providers/zai-coding-plan.ts`.

use crate::protocols::{open_responses, zai_chat, zai_messages};
use crate::provider::{AuthSource, Model, ModelDefinition, Provider};
use crate::schema::options::Compatibility;

pub(crate) const DEFAULT_CHAT_BASE_URL: &str = "https://api.z.ai/api/coding/paas/v4";
pub(crate) const DEFAULT_MESSAGES_BASE_URL: &str = "https://api.z.ai/api/anthropic/v1";
pub(crate) const DEFAULT_RESPONSES_BASE_URL: &str = "https://api.z.ai/api/v1";

/// Build the Z.AI Coding Plan provider reading `ZAI_API_KEY` lazily on each request.
///
/// Uses `id = "zai-coding-plan"` and `metadata_key = "zai"`.
/// Serves `chat-completions` (default), `messages`, and `responses`.
pub fn provider() -> Provider {
    Provider::builder("zai-coding-plan")
        .metadata_key("zai")
        .auth(AuthSource::bearer_env(["ZAI_API_KEY"]))
        .api(zai_chat::api().with(|o| {
            o.base_url = Some(DEFAULT_CHAT_BASE_URL.to_owned());
        }))
        .api(zai_messages::api().with(|o| {
            o.base_url = Some(DEFAULT_MESSAGES_BASE_URL.to_owned());
            o.compatibility = Compatibility {
                require_signature: Some(false),
                ..Compatibility::default()
            };
        }))
        .api(open_responses::api().with(|o| {
            o.base_url = Some(DEFAULT_RESPONSES_BASE_URL.to_owned());
        }))
        .build_builtin()
}

/// Build a Chat Completions model on a Z.AI Coding Plan [`Provider`].
pub fn chat_model(provider: &Provider, model_id: impl Into<crate::schema::ids::ModelId>) -> Model {
    provider.expect_model_for_kind(
        crate::api::ApiKind::Language,
        model_id,
        ModelDefinition::api("chat-completions"),
        "zai-coding-plan serves chat-completions",
    )
}

/// Build a Messages model on a Z.AI Coding Plan [`Provider`].
pub fn messages_model(
    provider: &Provider,
    model_id: impl Into<crate::schema::ids::ModelId>,
) -> Model {
    provider.expect_model_for_kind(
        crate::api::ApiKind::Language,
        model_id,
        ModelDefinition::api("messages"),
        "zai-coding-plan serves messages",
    )
}

/// Build a Responses model on a Z.AI Coding Plan [`Provider`].
pub fn responses_model(
    provider: &Provider,
    model_id: impl Into<crate::schema::ids::ModelId>,
) -> Model {
    provider.expect_model_for_kind(
        crate::api::ApiKind::Language,
        model_id,
        ModelDefinition::api("responses"),
        "zai-coding-plan serves responses",
    )
}
