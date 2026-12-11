//! Cloudflare Workers AI provider (`cloudflare_workers_ai::provider(config)`).
//!
//! Port of `packages/ai/src/providers/cloudflare-workers-ai.ts`: serves OpenAI-compatible Chat
//! Completions on `/client/v4/accounts/{account}/ai/v1` with `require_assistant_content: true`.

use crate::protocols::openai_chat;
use crate::provider::{AuthSource, Provider};
use crate::providers::cloudflare_shared::{
    WORKERS_AI_AUTH_ENV_VARS, ai_v1_base_url, workers_ai_compatibility,
};

#[cfg(feature = "image")]
pub use crate::protocols::cloudflare_workers_ai_images::CloudflareWorkersAiImageOptions;

/// Configuration for Cloudflare Workers AI.
#[derive(Debug, Clone, Default)]
pub struct CloudflareWorkersAiConfig {
    pub account_id: Option<String>,
    pub base_url: Option<String>,
    /// Accepted for shared connection settings with Cloudflare AI Gateway; never sent to Workers AI.
    pub gateway_id: Option<String>,
}

impl CloudflareWorkersAiConfig {
    pub fn account(account_id: impl Into<String>) -> Self {
        Self {
            account_id: Some(account_id.into()),
            ..Self::default()
        }
    }

    pub fn base_url(base_url: impl Into<String>) -> Self {
        Self {
            base_url: Some(base_url.into()),
            ..Self::default()
        }
    }

    pub fn gateway_id(mut self, gateway_id: impl Into<String>) -> Self {
        self.gateway_id = Some(gateway_id.into());
        self
    }
}

/// Build the Cloudflare Workers AI provider reading `CLOUDFLARE_API_KEY`,
/// `CLOUDFLARE_WORKERS_AI_TOKEN`, or `CLOUDFLARE_API_TOKEN` lazily.
///
/// Serves `chat-completions` on `/ai/v1`, plus `cloudflare-workers-ai-images` (with feature
/// `image`) and `cloudflare-run-decisions` (with feature `decision`) on `/ai/run`.
pub fn provider(config: CloudflareWorkersAiConfig) -> Provider {
    #[cfg(any(feature = "image", feature = "decision"))]
    let run_base = crate::providers::cloudflare_shared::run_base_url(
        config.account_id.as_deref(),
        config.base_url.as_deref(),
        "CloudflareWorkersAI",
    );

    let mut builder = Provider::builder("cloudflare-workers-ai")
        .auth(AuthSource::bearer_env(
            WORKERS_AI_AUTH_ENV_VARS.iter().copied(),
        ))
        .api(openai_chat::api().with(|o| {
            o.compatibility = workers_ai_compatibility();
        }));
    if let Some(url) = ai_v1_base_url(config.account_id.as_deref(), config.base_url.as_deref()) {
        builder = builder.base_url(url);
    }
    #[cfg(feature = "image")]
    {
        let image_api =
            crate::protocols::cloudflare_workers_ai_images::api().with(|o| match &run_base {
                Ok(url) => o.base_url = Some(url.clone()),
                Err(msg) => o.config_error = Some(msg.clone()),
            });
        builder = builder.api(image_api);
    }
    #[cfg(feature = "decision")]
    {
        let decision_api =
            crate::protocols::cloudflare_run_decisions::api().with(|o| match &run_base {
                Ok(url) => o.base_url = Some(url.clone()),
                Err(msg) => o.config_error = Some(msg.clone()),
            });
        builder = builder.api(decision_api);
    }
    builder.build_builtin()
}
