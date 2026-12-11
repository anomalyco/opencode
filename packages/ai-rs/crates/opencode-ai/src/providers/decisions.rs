//! Decision provider constructors covering every `@opencode/ai` `/decisions` entrypoint.
//!
//! Mirrors `packages/ai/src/providers/*/decisions.ts` for OpenAI, Google, OpenRouter,
//! Vercel AI Gateway, Baseten, Cloudflare Workers AI, Cloudflare AI Gateway, DigitalOcean,
//! OpenCode, TypeSafeAI, and OpenAI-compatible hosts.

use serde_json::Value;

use crate::error::{AiError, AiErrorReason, Result};
use crate::protocols::{cloudflare_run_decisions, google_decisions, openai_decisions, system_one};
use crate::provider::{AuthSource, Provider};
use crate::schema::options::MediaInput;
use crate::secret::Secret;

const CLOUDFLARE_WORKERS_AI_ENV: &[&str] = &[
    "CLOUDFLARE_API_KEY",
    "CLOUDFLARE_WORKERS_AI_TOKEN",
    "CLOUDFLARE_API_TOKEN",
];

const CLOUDFLARE_GATEWAY_ENV: &[&str] = &["CLOUDFLARE_API_TOKEN", "CF_AIG_TOKEN"];

/// OpenAI `/decisions` provider (`https://api.openai.com/v1`, `OPENAI_API_KEY`).
pub fn openai() -> Provider {
    Provider::builder("openai")
        .base_url(openai_decisions::DEFAULT_BASE_URL)
        .auth(AuthSource::bearer_env(["OPENAI_API_KEY"]))
        .api(openai_decisions::api())
        .build()
        .expect("openai decision provider is valid")
}

/// Google `/decisions` provider (`https://generativelanguage.googleapis.com/v1beta`, `x-goog-api-key`).
pub fn google() -> Provider {
    Provider::builder("google")
        .base_url(google_decisions::DEFAULT_BASE_URL)
        .auth(AuthSource::header_env(
            "x-goog-api-key",
            [
                "GOOGLE_GENERATIVE_AI_API_KEY",
                "GEMINI_API_KEY",
                "GOOGLE_API_KEY",
            ],
        ))
        .api(google_decisions::api())
        .build()
        .expect("google decision provider is valid")
}

/// OpenRouter System One decision provider (`media_input = State`, `OPENROUTER_API_KEY`).
pub fn openrouter() -> Provider {
    Provider::builder("openrouter")
        .base_url("https://openrouter.ai/api/v1")
        .auth(AuthSource::bearer_env(["OPENROUTER_API_KEY"]))
        .api(system_one::api().with(|o| {
            o.compatibility.media_input = Some(MediaInput::State);
        }))
        .build()
        .expect("openrouter decision provider is valid")
}

/// Vercel AI Gateway `/decisions` provider (`openai-decisions`).
pub fn vercel_ai_gateway() -> Provider {
    Provider::builder("vercel-ai-gateway")
        .base_url("https://ai-gateway.vercel.sh/v1")
        .auth(AuthSource::bearer_env([
            "AI_GATEWAY_API_KEY",
            "VERCEL_OIDC_TOKEN",
        ]))
        .api(openai_decisions::api())
        .build()
        .expect("vercel-ai-gateway decision provider is valid")
}

/// Baseten System One decision provider (reuses [`crate::providers::baseten::provider`]).
#[cfg(feature = "baseten")]
pub fn baseten() -> Provider {
    crate::providers::baseten::provider()
}

/// DigitalOcean System One decision provider (`TypeSafe-Danger-Zone-Images: true`).
pub fn digitalocean() -> Provider {
    Provider::builder("digitalocean")
        .base_url("https://inference.do-ai.run/v1")
        .auth(AuthSource::bearer_env([
            "DIGITALOCEAN_ACCESS_TOKEN",
            "DIGITALOCEAN_API_KEY",
            "DO_INFERENCE_API_KEY",
        ]))
        .api(system_one::api().with(|o| {
            o.headers
                .insert("typesafe-danger-zone-images".into(), "true".into());
        }))
        .build()
        .expect("digitalocean decision provider is valid")
}

/// OpenCode decision provider (reuses [`crate::providers::opencode::provider`]).
#[cfg(feature = "opencode")]
pub fn opencode() -> Provider {
    crate::providers::opencode::provider()
}

/// TypeSafeAI System One decision provider (reuses [`crate::providers::typesafe_ai::provider`]).
#[cfg(feature = "typesafe-ai")]
pub fn typesafe_ai() -> Provider {
    crate::providers::typesafe_ai::provider()
}

/// OpenAI-compatible System One decision provider (reuses [`crate::providers::openai_compatible::provider`]).
#[cfg(feature = "openai-compatible")]
pub fn openai_compatible(base_url: impl Into<String>) -> Provider {
    crate::providers::openai_compatible::provider(base_url)
}

/// OpenAI-compatible System One decision provider with an explicit provider ID.
#[cfg(feature = "openai-compatible")]
pub fn openai_compatible_with_id(id: impl Into<String>, base_url: impl Into<String>) -> Provider {
    crate::providers::openai_compatible::provider_with_id(id, base_url)
}

/// Settings for Cloudflare Workers AI decisions (`cloudflare-run-decisions`).
#[derive(Debug, Clone, Default)]
pub struct CloudflareWorkersAiDecisionSettings {
    pub account_id: Option<String>,
    pub base_url: Option<String>,
    pub api_key: Option<Secret>,
}

impl CloudflareWorkersAiDecisionSettings {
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

    pub fn api_key(mut self, key: impl Into<Secret>) -> Self {
        self.api_key = Some(key.into());
        self
    }
}

/// Cloudflare Workers AI Run API decision provider.
pub fn cloudflare_workers_ai(settings: CloudflareWorkersAiDecisionSettings) -> Result<Provider> {
    let run_base = derive_cloudflare_run_url(
        settings.account_id.as_deref(),
        settings.base_url.as_deref(),
        "cloudflare-workers-ai",
        "CloudflareWorkersAI",
    )?;
    let auth = match settings.api_key {
        Some(key) => AuthSource::bearer(key),
        None => AuthSource::bearer_env(CLOUDFLARE_WORKERS_AI_ENV.iter().copied()),
    };
    Provider::builder("cloudflare-workers-ai")
        .auth(auth)
        .api(cloudflare_run_decisions::api().with(|o| {
            o.base_url = Some(run_base);
        }))
        .build()
}

/// Settings for Cloudflare AI Gateway decisions (`cloudflare-run-decisions`).
#[derive(Debug, Clone, Default)]
pub struct CloudflareAiGatewayDecisionSettings {
    pub account_id: Option<String>,
    pub base_url: Option<String>,
    pub gateway_id: Option<String>,
    pub gateway_api_key: Option<Secret>,
    pub api_key: Option<Secret>,
    pub metadata: Option<Value>,
    pub cache_ttl: Option<u64>,
    pub cache_key: Option<String>,
    pub skip_cache: Option<bool>,
    pub collect_log: Option<bool>,
}

impl CloudflareAiGatewayDecisionSettings {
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

    pub fn api_key(mut self, key: impl Into<Secret>) -> Self {
        self.api_key = Some(key.into());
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

/// Cloudflare AI Gateway Run API decision provider.
pub fn cloudflare_ai_gateway(settings: CloudflareAiGatewayDecisionSettings) -> Result<Provider> {
    let run_base = derive_cloudflare_run_url(
        settings.account_id.as_deref(),
        settings.base_url.as_deref(),
        "cloudflare-ai-gateway",
        "CloudflareAIGateway",
    )?;
    let gateway = settings
        .gateway_id
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or("default")
        .to_owned();
    let key = settings.gateway_api_key.or(settings.api_key);
    let auth = match key {
        Some(secret) => AuthSource::bearer(secret),
        None => AuthSource::bearer_env(CLOUDFLARE_GATEWAY_ENV.iter().copied()),
    };

    let mut builder = Provider::builder("cloudflare-ai-gateway").auth(auth);
    if let Some(meta) = settings.metadata {
        let encoded = serde_json::to_string(&meta).map_err(|err| {
            AiError::invalid_request(format!("Failed to encode cf-aig-metadata: {err}"))
        })?;
        builder = builder.header("cf-aig-metadata", encoded);
    }
    if let Some(ttl) = settings.cache_ttl {
        builder = builder.header("cf-aig-cache-ttl", ttl.to_string());
    }
    if let Some(cache_key) = settings.cache_key {
        builder = builder.header("cf-aig-cache-key", cache_key);
    }
    if let Some(skip) = settings.skip_cache {
        builder = builder.header("cf-aig-skip-cache", skip.to_string());
    }
    if let Some(collect) = settings.collect_log {
        builder = builder.header("cf-aig-collect-log", collect.to_string());
    }

    builder
        .api(cloudflare_run_decisions::api().with(|o| {
            o.base_url = Some(run_base);
            o.headers.insert("cf-aig-gateway-id".into(), gateway);
        }))
        .build()
}

fn derive_cloudflare_run_url(
    account_id: Option<&str>,
    base_url: Option<&str>,
    provider_id: &str,
    name: &str,
) -> Result<String> {
    let ai_v1 = match (base_url, account_id) {
        (Some(url), _) => url.trim_end_matches('/').to_owned(),
        (None, Some(account)) if !account.trim().is_empty() => format!(
            "https://api.cloudflare.com/client/v4/accounts/{}/ai/v1",
            url::form_urlencoded::byte_serialize(account.as_bytes()).collect::<String>()
        ),
        (None, _) => {
            return Err(AiError::new(AiErrorReason::ProviderConfiguration {
                message: format!("{name}.configure requires accountId unless baseURL is supplied"),
                provider: provider_id.to_owned(),
            }));
        }
    };
    let Some(prefix) = ai_v1.strip_suffix("/ai/v1") else {
        return Err(AiError::new(AiErrorReason::ProviderConfiguration {
            message: format!(
                "{name} needs accountId or a baseURL ending in /ai/v1 to derive the Run API base"
            ),
            provider: provider_id.to_owned(),
        }));
    };
    Ok(format!("{prefix}/ai/run"))
}
