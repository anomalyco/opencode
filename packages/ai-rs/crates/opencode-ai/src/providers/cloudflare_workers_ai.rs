//! Cloudflare Workers AI provider ([`CloudflareWorkersAi`]).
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
#[derive(Clone, Default)]
#[non_exhaustive]
pub struct CloudflareWorkersAiConfig {
    /// Account ID.
    pub account_id: Option<String>,
    /// Base URL override for outbound requests.
    pub base_url: Option<String>,
    /// Accepted for shared connection settings with Cloudflare AI Gateway; never sent to Workers AI.
    pub gateway_id: Option<String>,
}

impl std::fmt::Debug for CloudflareWorkersAiConfig {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("CloudflareWorkersAiConfig")
            .field("account_id", &self.account_id)
            .field(
                "base_url",
                &crate::secret::RedactedOptUrl(self.base_url.as_deref()),
            )
            .field("gateway_id", &self.gateway_id)
            .finish()
    }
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
    @without_base_url
    /// Typed Cloudflare Workers AI provider handle serving Chat Completions, images, and decisions.
    pub struct CloudflareWorkersAi;
}
impl_provider_language!(CloudflareWorkersAi);

impl CloudflareWorkersAi {
    /// Return a modified copy overriding `base_url` and re-deriving the `/ai/run` base for image
    /// and decision APIs.
    pub fn base_url(mut self, base_url: impl Into<String>) -> Self {
        let base_url = base_url.into();
        #[cfg(any(feature = "image", feature = "decision"))]
        let run_base = crate::providers::cloudflare_shared::run_base_url(
            None,
            Some(&base_url),
            "CloudflareWorkersAI",
        );
        #[cfg(feature = "image")]
        self.inner.update_api_overrides(
            crate::api::ApiKind::Image,
            "cloudflare-workers-ai-images",
            |o| match &run_base {
                Ok(url) => {
                    o.base_url = Some(url.clone());
                    o.config_error = None;
                }
                Err(msg) => {
                    o.base_url = None;
                    o.config_error = Some(msg.clone());
                }
            },
        );
        #[cfg(feature = "decision")]
        self.inner.update_api_overrides(
            crate::api::ApiKind::Decision,
            "cloudflare-run-decisions",
            |o| match &run_base {
                Ok(url) => {
                    o.base_url = Some(url.clone());
                    o.config_error = None;
                }
                Err(msg) => {
                    o.base_url = None;
                    o.config_error = Some(msg.clone());
                }
            },
        );
        self.inner.set_default_base_url(Some(base_url));
        self
    }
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
    #[cfg(feature = "catalog")]
    {
        builder = builder.catalog(crate::catalog::cloudflare_workers_ai());
    }
    builder.build_builtin()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn config_debug_redacts_base_url_credentials() {
        let cfg = CloudflareWorkersAiConfig::base_url(
            "https://proxy.example.com/ai/v1?api_key=secret123",
        );
        let rendered = format!("{cfg:?}");
        assert!(
            !rendered.contains("secret123"),
            "leaked secret in {rendered}"
        );
    }

    #[cfg(any(feature = "image", feature = "decision"))]
    #[test]
    fn post_build_base_url_derives_run_urls() {
        let wai = CloudflareWorkersAi::account("acct")
            .build()
            .base_url("https://proxy.example.com/ai/v1");
        assert_eq!(
            wai.model("@cf/meta/llama-3").base_url(),
            Some("https://proxy.example.com/ai/v1")
        );
        #[cfg(feature = "image")]
        assert_eq!(
            wai.image("@cf/black-forest-labs/flux-1-schnell")
                .unwrap()
                .base_url(),
            Some("https://proxy.example.com/ai/run")
        );
        #[cfg(feature = "decision")]
        assert_eq!(
            wai.decision("@cf/meta/llama-guard-3-8b")
                .unwrap()
                .base_url(),
            Some("https://proxy.example.com/ai/run")
        );

        let invalid = wai.base_url("https://proxy.example.com/custom");
        #[cfg(feature = "decision")]
        assert!(matches!(
            invalid
                .decision("@cf/meta/llama-guard-3-8b")
                .unwrap_err()
                .reason(),
            crate::error::AiErrorReason::ProviderConfiguration { .. }
        ));
        #[cfg(feature = "image")]
        assert!(matches!(
            invalid
                .image("@cf/black-forest-labs/flux-1-schnell")
                .unwrap_err()
                .reason(),
            crate::error::AiErrorReason::ProviderConfiguration { .. }
        ));
    }
}
