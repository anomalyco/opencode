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
    /// Account ID.
    pub account_id: Option<String>,
    /// Base URL override for outbound requests.
    pub base_url: Option<String>,
    /// Accepted for shared connection settings with Cloudflare AI Gateway; never sent to Workers AI.
    pub gateway_id: Option<String>,
}

impl CloudflareWorkersAiConfig {
    /// Account.
    pub fn account(account_id: impl Into<String>) -> Self {
        Self {
            account_id: Some(account_id.into()),
            ..Self::default()
        }
    }

    /// Base URL.
    pub fn base_url(base_url: impl Into<String>) -> Self {
        Self {
            base_url: Some(base_url.into()),
            ..Self::default()
        }
    }

    /// Set gateway ID.
    pub fn gateway_id(mut self, gateway_id: impl Into<String>) -> Self {
        self.gateway_id = Some(gateway_id.into());
        self
    }
}

define_provider_handle! {
    /// Typed Cloudflare Workers AI provider handle serving Chat Completions, images, and decisions.
    pub struct CloudflareWorkersAi;
}
impl_provider_language!(CloudflareWorkersAi);

impl CloudflareWorkersAi {
    /// Start configuring a Cloudflare Workers AI provider.
    pub fn builder() -> CloudflareWorkersAiConfig {
        CloudflareWorkersAiConfig::default()
    }

    /// Start configuring a Cloudflare Workers AI provider for a Cloudflare account ID.
    pub fn account(account_id: impl Into<String>) -> CloudflareWorkersAiConfig {
        CloudflareWorkersAiConfig::account(account_id)
    }

    /// Start configuring a Cloudflare Workers AI provider targeting an explicit base URL.
    pub fn from_base_url(base_url: impl Into<String>) -> CloudflareWorkersAiConfig {
        CloudflareWorkersAiConfig::base_url(base_url)
    }

    /// Build a Cloudflare Workers AI provider from [`CloudflareWorkersAiConfig`].
    pub fn from_config(config: CloudflareWorkersAiConfig) -> Self {
        Self::from_provider(build_workers_ai_provider(config))
    }

    /// Build a Cloudflare Workers AI image model (fails with `ProviderConfiguration` when
    /// neither `account_id` nor a compatible `base_url` was configured).
    #[cfg(feature = "image")]
    pub fn image(
        &self,
        model_id: impl Into<crate::schema::ids::ModelId>,
    ) -> crate::error::Result<crate::provider::Model> {
        self.inner.try_image(model_id)
    }

    /// Build a Cloudflare Workers AI image model with explicit overrides.
    #[cfg(feature = "image")]
    pub fn image_with(
        &self,
        model_id: impl Into<crate::schema::ids::ModelId>,
        definition: crate::provider::ModelDefinition,
    ) -> crate::error::Result<crate::provider::Model> {
        self.inner.try_image_with(model_id, definition)
    }

    /// Build a Cloudflare Workers AI decision model (fails with `ProviderConfiguration` when
    /// neither `account_id` nor a compatible `base_url` was configured).
    #[cfg(feature = "decision")]
    pub fn decision(
        &self,
        model_id: impl Into<crate::schema::ids::ModelId>,
    ) -> crate::error::Result<crate::provider::Model> {
        self.inner.try_decision(model_id)
    }

    /// Build a Cloudflare Workers AI decision model with explicit overrides.
    #[cfg(feature = "decision")]
    pub fn decision_with(
        &self,
        model_id: impl Into<crate::schema::ids::ModelId>,
        definition: crate::provider::ModelDefinition,
    ) -> crate::error::Result<crate::provider::Model> {
        self.inner.try_decision_with(model_id, definition)
    }
}

impl CloudflareWorkersAiConfig {
    /// Finalize this configuration into a [`CloudflareWorkersAi`] provider handle.
    pub fn build(self) -> CloudflareWorkersAi {
        CloudflareWorkersAi::from_config(self)
    }
}

fn build_workers_ai_provider(config: CloudflareWorkersAiConfig) -> Provider {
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
