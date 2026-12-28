//! Z.AI Coding Plan provider ([`ZaiCodingPlan`]).
//!
//! Port of `packages/ai/src/providers/zai-coding-plan.ts`.

use crate::api::ApiKind;
use crate::protocols::{open_responses, zai_chat, zai_messages};
use crate::provider::{AuthSource, Provider};
use crate::schema::options::Compatibility;
pub use crate::schema::provider_options::ZaiChatOptions;

pub(crate) const DEFAULT_CHAT_BASE_URL: &str = "https://api.z.ai/api/coding/paas/v4";
pub(crate) const DEFAULT_MESSAGES_BASE_URL: &str = "https://api.z.ai/api/anthropic/v1";
pub(crate) const DEFAULT_RESPONSES_BASE_URL: &str = "https://api.z.ai/api/v1";

define_provider_handle! {
    /// Typed Z.AI Coding Plan provider handle serving Chat Completions, Messages, and Responses.
    pub struct ZaiCodingPlan;
}
impl_provider_default_from_env!(ZaiCodingPlan);
impl_provider_language!(ZaiCodingPlan);
impl_provider_named_api!(
    ZaiCodingPlan,
    chat,
    ApiKind::Language,
    "chat-completions",
    "Build a Z.AI Coding Plan Chat Completions model."
);
impl_provider_named_api!(
    ZaiCodingPlan,
    messages,
    ApiKind::Language,
    "messages",
    "Build a Z.AI Coding Plan Anthropic Messages model."
);
impl_provider_named_api!(
    ZaiCodingPlan,
    responses,
    ApiKind::Language,
    "responses",
    "Build a Z.AI Coding Plan Open Responses model."
);

impl ZaiCodingPlan {
    /// Build the Z.AI Coding Plan provider reading `ZAI_API_KEY` lazily on each request.
    ///
    /// Uses `id = "zai-coding-plan"` and `metadata_key = "zai"`.
    pub fn from_env() -> Self {
        let pb = Provider::builder("zai-coding-plan")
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
            }));
        #[cfg(feature = "catalog")]
        let pb = pb.catalog(crate::catalog::zai_coding_plan().clone());
        Self::from_provider(pb.build_builtin())
    }
}
