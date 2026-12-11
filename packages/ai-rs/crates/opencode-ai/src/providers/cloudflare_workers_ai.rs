//! Cloudflare Workers AI provider (`cloudflare_workers_ai::provider(config)`).
//!
//! Port of `packages/ai/src/providers/cloudflare-workers-ai.ts`: serves OpenAI-compatible Chat
//! Completions on `/client/v4/accounts/{account}/ai/v1` with `require_assistant_content: true`.

use crate::protocols::openai_chat;
use crate::provider::{AuthSource, Provider};
use crate::providers::cloudflare_shared::{
    WORKERS_AI_AUTH_ENV_VARS, ai_v1_base_url, workers_ai_compatibility,
};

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
pub fn provider(config: CloudflareWorkersAiConfig) -> Provider {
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
    builder
        .build()
        .expect("cloudflare-workers-ai provider definition is valid")
}
