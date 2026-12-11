//! Cloudflare AI Gateway provider (`cloudflare_ai_gateway::provider(config)`).
//!
//! Port of `packages/ai/src/providers/cloudflare-ai-gateway.ts`:
//! - Chat uses the Cloudflare REST API (`/client/v4/accounts/{account}/ai/v1`) with
//!   `cf-aig-gateway-id` and `Authorization: Bearer`.
//! - OpenAI Responses and Anthropic Messages use the native passthrough endpoints
//!   (`https://gateway.ai.cloudflare.com/v1/{account}/{gateway}/{openai|anthropic/v1}`) with
//!   `cf-aig-authorization: Bearer` unless a custom `base_url` overrides all endpoints.

use std::sync::Arc;

use serde_json::Value;

use crate::protocols::{anthropic_messages, open_responses, openai_chat};
use crate::provider::{AuthSource, Model, ModelDefinition, Provider};
use crate::providers::cloudflare_shared::{
    GATEWAY_AUTH_ENV_VARS, ai_v1_base_url, encode_path_segment, gateway_compatibility,
};
use crate::secret::Secret;

/// Configuration for Cloudflare AI Gateway.
#[derive(Debug, Clone, Default)]
pub struct CloudflareAiGatewayConfig {
    pub account_id: Option<String>,
    pub base_url: Option<String>,
    pub gateway_id: Option<String>,
    pub gateway_api_key: Option<Secret>,
    pub metadata: Option<Value>,
    pub cache_ttl: Option<u64>,
    pub cache_key: Option<String>,
    pub skip_cache: Option<bool>,
    pub collect_log: Option<bool>,
}

impl CloudflareAiGatewayConfig {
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

    pub fn gateway_api_key(mut self, key: impl Into<Secret>) -> Self {
        self.gateway_api_key = Some(key.into());
        self
    }

    pub fn metadata(mut self, metadata: Value) -> Self {
        self.metadata = Some(metadata);
        self
    }

    pub fn cache_ttl(mut self, ttl: u64) -> Self {
        self.cache_ttl = Some(ttl);
        self
    }

    pub fn cache_key(mut self, key: impl Into<String>) -> Self {
        self.cache_key = Some(key.into());
        self
    }

    pub fn skip_cache(mut self, skip: bool) -> Self {
        self.skip_cache = Some(skip);
        self
    }

    pub fn collect_log(mut self, collect: bool) -> Self {
        self.collect_log = Some(collect);
        self
    }
}

/// Build the Cloudflare AI Gateway provider from [`CloudflareAiGatewayConfig`].
pub fn provider(config: CloudflareAiGatewayConfig) -> Provider {
    let gateway = config
        .gateway_id
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or("default")
        .to_owned();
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

    let responses_api = open_responses::api().with(|o| {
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

    let built = builder.build_builtin();

    match config.gateway_api_key {
        Some(key) => built.api_key(key),
        None => built,
    }
}

/// Build a model routing `openai/*` -> Responses, `anthropic/*` -> Messages, and all others -> Chat
/// (stripping upstream prefixes on native passthrough endpoints, matching `CloudflareAIGateway.model`).
pub fn model_for(config: CloudflareAiGatewayConfig, model_id: &str) -> Model {
    let native = config.base_url.is_none();
    let prov = provider(config);
    if let Some(rest) = model_id.strip_prefix("openai/") {
        let id = if native { rest } else { model_id };
        return prov.expect_model_for_kind(
            crate::api::ApiKind::Language,
            id,
            ModelDefinition::api("responses"),
            "cloudflare-ai-gateway serves responses",
        );
    }
    if let Some(rest) = model_id.strip_prefix("anthropic/") {
        let id = if native {
            rest.replace('.', "-")
        } else {
            model_id.to_owned()
        };
        return prov.expect_model_for_kind(
            crate::api::ApiKind::Language,
            id,
            ModelDefinition::api("messages"),
            "cloudflare-ai-gateway serves messages",
        );
    }
    let id = model_id.strip_prefix("workers-ai/").unwrap_or(model_id);
    prov.expect_model_for_kind(
        crate::api::ApiKind::Language,
        id,
        ModelDefinition::api("chat-completions"),
        "cloudflare-ai-gateway serves chat-completions",
    )
}
