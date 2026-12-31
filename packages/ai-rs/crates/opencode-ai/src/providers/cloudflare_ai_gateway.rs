//! Cloudflare AI Gateway provider ([`CloudflareAiGateway`]).
//!
//! Port of `packages/ai/src/providers/cloudflare-ai-gateway.ts`:
//! - Chat uses the Cloudflare REST API (`/client/v4/accounts/{account}/ai/v1`) with
//!   `cf-aig-gateway-id` and `Authorization: Bearer`.
//! - OpenAI Responses and Anthropic Messages use the native passthrough endpoints
//!   (`https://gateway.ai.cloudflare.com/v1/{account}/{gateway}/{openai|anthropic/v1}`) with
//!   `cf-aig-authorization: Bearer` unless a custom `base_url` overrides all endpoints.

use std::sync::Arc;

use serde_json::Value;

use crate::protocols::{anthropic_messages, open_responses, openai_chat, openai_responses};
use crate::provider::{AuthSource, Model, ModelDefinition, Provider};
use crate::providers::cloudflare_shared::{
    GATEWAY_AUTH_ENV_VARS, ai_v1_base_url, encode_path_segment, gateway_compatibility,
};
use crate::secret::Secret;

/// Configuration for Cloudflare AI Gateway.
#[derive(Clone, Default)]
#[non_exhaustive]
pub struct CloudflareAiGatewayConfig {
    /// Account ID.
    pub account_id: Option<String>,
    /// Base URL override for outbound requests.
    pub base_url: Option<String>,
    /// Gateway ID.
    pub gateway_id: Option<String>,
    /// Gateway API key.
    pub gateway_api_key: Option<Secret>,
    /// Metadata.
    pub metadata: Option<Value>,
    /// Cache TTL.
    pub cache_ttl: Option<u64>,
    /// Cache key.
    pub cache_key: Option<String>,
    /// Skip cache.
    pub skip_cache: Option<bool>,
    /// Collect log.
    pub collect_log: Option<bool>,
}

impl std::fmt::Debug for CloudflareAiGatewayConfig {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("CloudflareAiGatewayConfig")
            .field("account_id", &self.account_id)
            .field(
                "base_url",
                &crate::secret::RedactedOptUrl(self.base_url.as_deref()),
            )
            .field("gateway_id", &self.gateway_id)
            .field("gateway_api_key", &self.gateway_api_key)
            .field("metadata", &self.metadata)
            .field("cache_ttl", &self.cache_ttl)
            .field("cache_key", &self.cache_key)
            .field("skip_cache", &self.skip_cache)
            .field("collect_log", &self.collect_log)
            .finish()
    }
}

impl CloudflareAiGatewayConfig {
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

    /// Set gateway API key.
    pub fn gateway_api_key(mut self, key: impl Into<Secret>) -> Self {
        self.gateway_api_key = Some(key.into());
        self
    }

    /// Set metadata.
    pub fn metadata(mut self, metadata: Value) -> Self {
        self.metadata = Some(metadata);
        self
    }

    /// Set cache TTL.
    pub fn cache_ttl(mut self, ttl: u64) -> Self {
        self.cache_ttl = Some(ttl);
        self
    }

    /// Set cache key.
    pub fn cache_key(mut self, key: impl Into<String>) -> Self {
        self.cache_key = Some(key.into());
        self
    }

    /// Set skip cache.
    pub fn skip_cache(mut self, skip: bool) -> Self {
        self.skip_cache = Some(skip);
        self
    }

    /// Set collect log.
    pub fn collect_log(mut self, collect: bool) -> Self {
        self.collect_log = Some(collect);
        self
    }
}

/// Typed Cloudflare AI Gateway provider handle serving Chat Completions, OpenAI Responses,
/// Anthropic Messages, and decisions.
#[derive(Debug, Clone)]
pub struct CloudflareAiGateway {
    inner: Provider,
    gateway_id: String,
    native_passthrough: bool,
}

impl CloudflareAiGateway {
    /// Start configuring a Cloudflare AI Gateway provider.
    pub fn builder() -> CloudflareAiGatewayConfig {
        CloudflareAiGatewayConfig::default()
    }

    /// Start configuring a Cloudflare AI Gateway provider for a Cloudflare account ID.
    pub fn account(account_id: impl Into<String>) -> CloudflareAiGatewayConfig {
        CloudflareAiGatewayConfig::account(account_id)
    }

    /// Start configuring a Cloudflare AI Gateway provider targeting an explicit base URL.
    pub fn from_base_url(base_url: impl Into<String>) -> CloudflareAiGatewayConfig {
        CloudflareAiGatewayConfig::base_url(base_url)
    }

    /// Build a Cloudflare AI Gateway provider from [`CloudflareAiGatewayConfig`].
    pub fn from_config(config: CloudflareAiGatewayConfig) -> Self {
        let native_passthrough = config.base_url.is_none();
        let gateway_id = normalize_gateway_id(config.gateway_id.as_deref());
        Self {
            inner: build_gateway_provider(config, &gateway_id),
            gateway_id,
            native_passthrough,
        }
    }

    /// Set ID.
    pub fn id(&self) -> &crate::schema::ids::ProviderId {
        self.inner.id()
    }

    /// All model IDs bundled in this provider's models.dev catalog (empty if none).
    pub fn models(&self) -> Vec<&str> {
        self.inner.models()
    }

    /// Set API key.
    pub fn api_key(mut self, key: impl Into<Secret>) -> Self {
        self.inner = self.inner.api_key(key);
        self
    }

    /// Set no auth.
    pub fn no_auth(mut self) -> Self {
        self.inner = self.inner.no_auth();
        self
    }

    /// Set auth.
    pub fn auth(mut self, auth: AuthSource) -> Self {
        self.inner = self.inner.auth(auth);
        self
    }

    /// Set base URL.
    pub fn base_url(mut self, base_url: impl Into<String>) -> Self {
        let base_url = base_url.into();
        #[cfg(feature = "decision")]
        {
            let run_base = crate::providers::cloudflare_shared::run_base_url(
                None,
                Some(&base_url),
                "CloudflareAIGateway",
            );
            self.inner.update_api_overrides(
                crate::api::ApiKind::Decision,
                "cloudflare-run-decisions",
                |o| match run_base {
                    Ok(url) => {
                        o.base_url = Some(url);
                        o.config_error = None;
                    }
                    Err(msg) => {
                        o.base_url = None;
                        o.config_error = Some(msg);
                    }
                },
            );
        }
        self.inner.set_default_base_url(Some(base_url));
        if self.native_passthrough {
            for name in ["responses", "messages"] {
                self.inner
                    .update_api_overrides(crate::api::ApiKind::Language, name, |o| {
                        o.base_url = None;
                        o.auth = None;
                        o.http
                            .headers
                            .insert("cf-aig-gateway-id".into(), self.gateway_id.clone());
                    });
            }
            self.native_passthrough = false;
        }
        self
    }

    /// Set header.
    pub fn header(mut self, name: impl Into<String>, value: impl Into<String>) -> Self {
        self.inner = self.inner.header(name, value);
        self
    }

    /// Return as provider.
    pub fn as_provider(&self) -> &Provider {
        &self.inner
    }

    /// Into provider.
    pub fn into_provider(self) -> Provider {
        self.inner
    }

    /// Build a language [`Model`], routing `openai/*` -> Responses, `anthropic/*` -> Messages,
    /// and all others -> Chat (stripping upstream prefixes on native passthrough endpoints).
    pub fn model(&self, model_id: impl Into<crate::schema::ids::ModelId>) -> Model {
        let raw = model_id.into();
        let id_str = raw.as_str();
        if let Some(rest) = id_str.strip_prefix("openai/") {
            let id = if self.native_passthrough {
                rest
            } else {
                id_str
            };
            return self.inner.expect_model_for_kind(
                crate::api::ApiKind::Language,
                id,
                ModelDefinition::api("responses"),
                "cloudflare-ai-gateway serves responses",
            );
        }
        if let Some(rest) = id_str.strip_prefix("anthropic/") {
            let id = if self.native_passthrough {
                rest.replace('.', "-")
            } else {
                id_str.to_owned()
            };
            return self.inner.expect_model_for_kind(
                crate::api::ApiKind::Language,
                id,
                ModelDefinition::api("messages"),
                "cloudflare-ai-gateway serves messages",
            );
        }
        let (id, def) = match id_str.strip_prefix("workers-ai/") {
            Some(rest) => (
                rest,
                ModelDefinition::api("chat-completions")
                    .compatibility(crate::providers::cloudflare_shared::workers_ai_compatibility()),
            ),
            None => (id_str, ModelDefinition::api("chat-completions")),
        };
        self.inner.expect_model_for_kind(
            crate::api::ApiKind::Language,
            id,
            def,
            "cloudflare-ai-gateway serves chat-completions",
        )
    }

    /// Build a language [`Model`] with explicit API selection and/or overrides.
    pub fn model_with(
        &self,
        model_id: impl Into<crate::schema::ids::ModelId>,
        definition: ModelDefinition,
    ) -> crate::error::Result<Model> {
        self.inner.try_model_with(model_id, definition)
    }

    /// Build a Cloudflare AI Gateway Chat Completions model.
    pub fn chat(&self, model_id: impl Into<crate::schema::ids::ModelId>) -> Model {
        self.inner.expect_model_for_kind(
            crate::api::ApiKind::Language,
            model_id,
            ModelDefinition::api("chat-completions"),
            "cloudflare-ai-gateway serves chat-completions",
        )
    }

    /// Build a Cloudflare AI Gateway OpenAI Responses model.
    pub fn responses(&self, model_id: impl Into<crate::schema::ids::ModelId>) -> Model {
        self.inner.expect_model_for_kind(
            crate::api::ApiKind::Language,
            model_id,
            ModelDefinition::api("responses"),
            "cloudflare-ai-gateway serves responses",
        )
    }

    /// Build a Cloudflare AI Gateway Anthropic Messages model.
    pub fn messages(&self, model_id: impl Into<crate::schema::ids::ModelId>) -> Model {
        self.inner.expect_model_for_kind(
            crate::api::ApiKind::Language,
            model_id,
            ModelDefinition::api("messages"),
            "cloudflare-ai-gateway serves messages",
        )
    }

    /// Build a Cloudflare AI Gateway decision model (fails with `ProviderConfiguration` when
    /// neither `account_id` nor a compatible `base_url` was configured).
    #[cfg(feature = "decision")]
    pub fn decision(
        &self,
        model_id: impl Into<crate::schema::ids::ModelId>,
    ) -> crate::error::Result<Model> {
        self.inner.try_decision(model_id)
    }

    /// Build a Cloudflare AI Gateway decision model with explicit API selection and/or overrides.
    #[cfg(feature = "decision")]
    pub fn decision_with(
        &self,
        model_id: impl Into<crate::schema::ids::ModelId>,
        definition: ModelDefinition,
    ) -> crate::error::Result<Model> {
        self.inner.try_decision_with(model_id, definition)
    }
}

impl AsRef<Provider> for CloudflareAiGateway {
    fn as_ref(&self) -> &Provider {
        &self.inner
    }
}

impl From<CloudflareAiGateway> for Provider {
    fn from(provider: CloudflareAiGateway) -> Self {
        provider.inner
    }
}

impl CloudflareAiGatewayConfig {
    /// Finalize this configuration into a [`CloudflareAiGateway`] provider handle.
    pub fn build(self) -> CloudflareAiGateway {
        CloudflareAiGateway::from_config(self)
    }
}

fn normalize_gateway_id(gateway_id: Option<&str>) -> String {
    gateway_id
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or("default")
        .to_owned()
}

fn build_gateway_provider(config: CloudflareAiGatewayConfig, gateway: &str) -> Provider {
    let gateway = gateway.to_owned();
    let native = config.base_url.is_none();

    let passthrough = |upstream: &str| -> Option<String> {
        let account = config.account_id.as_deref().filter(|s| !s.is_empty())?;
        Some(format!(
            "https://gateway.ai.cloudflare.com/v1/{}/{}/{upstream}",
            encode_path_segment(account),
            encode_path_segment(&gateway)
        ))
    };

    let gateway_auth = AuthSource::header_bearer_env(
        "cf-aig-authorization",
        GATEWAY_AUTH_ENV_VARS.iter().copied(),
    );

    let chat_api = openai_chat::api().with(|o| {
        o.http
            .headers
            .insert("cf-aig-gateway-id".into(), gateway.clone());
        o.model_compatibility = Some(Arc::new(gateway_compatibility));
    });

    let responses_api = openai_responses::api().with(|o| {
        o.native_defaults = open_responses::stateless_responses();
        if native {
            o.base_url = passthrough("openai");
            o.auth = Some(gateway_auth.clone());
        } else {
            o.http
                .headers
                .insert("cf-aig-gateway-id".into(), gateway.clone());
        }
    });

    let messages_api = anthropic_messages::api().with(|o| {
        if native {
            o.base_url = passthrough("anthropic/v1");
            o.auth = Some(gateway_auth.clone());
        } else {
            o.http
                .headers
                .insert("cf-aig-gateway-id".into(), gateway.clone());
        }
    });

    let mut builder = Provider::builder("cloudflare-ai-gateway")
        .auth(AuthSource::bearer_env(
            GATEWAY_AUTH_ENV_VARS.iter().copied(),
        ))
        .api(chat_api)
        .api(responses_api)
        .api(messages_api);

    #[cfg(feature = "decision")]
    {
        let run_base = crate::providers::cloudflare_shared::run_base_url(
            config.account_id.as_deref(),
            config.base_url.as_deref(),
            "CloudflareAIGateway",
        );
        let decision_api = crate::protocols::cloudflare_run_decisions::api().with(|o| {
            match run_base {
                Ok(url) => o.base_url = Some(url),
                Err(msg) => o.config_error = Some(msg),
            }
            o.headers
                .insert("cf-aig-gateway-id".into(), gateway.clone());
        });
        builder = builder.api(decision_api);
    }

    if let Some(url) = ai_v1_base_url(config.account_id.as_deref(), config.base_url.as_deref()) {
        builder = builder.base_url(url);
    }
    if let Some(meta) = &config.metadata
        && let Ok(encoded) = serde_json::to_string(meta)
    {
        builder = builder.header("cf-aig-metadata", encoded);
    }
    if let Some(ttl) = config.cache_ttl {
        builder = builder.header("cf-aig-cache-ttl", ttl.to_string());
    }
    if let Some(key) = &config.cache_key {
        builder = builder.header("cf-aig-cache-key", key.clone());
    }
    if let Some(skip) = config.skip_cache {
        builder = builder.header("cf-aig-skip-cache", skip.to_string());
    }
    if let Some(log) = config.collect_log {
        builder = builder.header("cf-aig-collect-log", log.to_string());
    }

    #[cfg(feature = "catalog")]
    {
        builder = builder.catalog(crate::catalog::cloudflare_ai_gateway());
    }
    let built = builder.build_builtin();

    match config.gateway_api_key {
        Some(key) => built.api_key(key),
        None => built,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn config_debug_redacts_base_url_credentials() {
        let cfg = CloudflareAiGatewayConfig::base_url(
            "https://proxy.example.com/ai/v1?api_key=secret123",
        );
        let rendered = format!("{cfg:?}");
        assert!(
            !rendered.contains("secret123"),
            "leaked secret in {rendered}"
        );
    }

    #[cfg(feature = "decision")]
    #[test]
    fn cloudflare_ai_gateway_decision_without_account_does_not_panic() {
        let err = CloudflareAiGateway::builder()
            .build()
            .decision("@cf/meta/llama-guard-3-8b")
            .unwrap_err();
        assert!(matches!(
            err.reason(),
            crate::error::AiErrorReason::ProviderConfiguration { .. }
        ));
    }

    #[cfg(feature = "decision")]
    #[test]
    fn post_build_base_url_derives_decision_run_url() {
        let gw = CloudflareAiGateway::account("acct")
            .build()
            .base_url("https://proxy.example.com/ai/v1/");
        assert_eq!(
            gw.chat("llama").base_url(),
            Some("https://proxy.example.com/ai/v1/")
        );
        assert_eq!(
            gw.responses("gpt-5").base_url(),
            Some("https://proxy.example.com/ai/v1/")
        );
        assert_eq!(
            gw.decision("@cf/meta/llama-guard-3-8b").unwrap().base_url(),
            Some("https://proxy.example.com/ai/run")
        );

        let from_empty = CloudflareAiGateway::builder()
            .build()
            .base_url("https://proxy.example.com/ai/v1");
        assert_eq!(
            from_empty
                .decision("@cf/meta/llama-guard-3-8b")
                .unwrap()
                .base_url(),
            Some("https://proxy.example.com/ai/run")
        );

        let invalid = gw
            .base_url("https://proxy.example.com/custom")
            .decision("@cf/meta/llama-guard-3-8b")
            .unwrap_err();
        assert!(matches!(
            invalid.reason(),
            crate::error::AiErrorReason::ProviderConfiguration { .. }
        ));
    }
}
