//! Z.AI standard API provider (`zai::provider()`).
//!
//! Port of `packages/ai/src/providers/zai.ts`.

use crate::protocols::zai_chat;
use crate::provider::{AuthSource, Model, ModelDefinition, Provider};

pub(crate) const DEFAULT_BASE_URL: &str = "https://api.z.ai/api/paas/v4";

#[cfg(feature = "image")]
pub use crate::protocols::zai_images::ZaiImageOptions;

/// Build the Z.AI standard provider reading `ZAI_API_KEY` lazily on each request.
///
/// Serves `chat-completions` (default) and `zai-images` (with feature `image`).
pub fn provider() -> Provider {
    let mut pb = Provider::builder("zai")
        .auth(AuthSource::bearer_env(["ZAI_API_KEY"]))
        .api(zai_chat::api().with(|o| {
            o.base_url = Some(DEFAULT_BASE_URL.to_owned());
        }));
    #[cfg(feature = "image")]
    {
        pb = pb.api(crate::protocols::zai_images::api().with(|o| {
            o.base_url = Some(DEFAULT_BASE_URL.to_owned());
        }));
    }
    pb.build_builtin()
}

/// Build a Chat Completions model on a Z.AI [`Provider`].
pub fn chat_model(provider: &Provider, model_id: impl Into<crate::schema::ids::ModelId>) -> Model {
    provider.expect_model_for_kind(
        crate::api::ApiKind::Language,
        model_id,
        ModelDefinition::api("chat-completions"),
        "zai serves chat-completions",
    )
}
