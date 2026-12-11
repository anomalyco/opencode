//! Image provider constructors covering every `@opencode/ai` image entrypoint.
//!
//! Mirrors `packages/ai/src/providers/*/images.ts` for OpenAI, Google, Google Vertex, xAI,
//! OpenRouter, Vercel AI Gateway, Azure, DeepInfra, DigitalOcean, Alibaba, Cloudflare Workers AI,
//! Meta, MiniMax, and Z.ai without colliding with parallel language provider PRs.

use std::sync::Arc;

use serde_json::{Map, Value};

use crate::error::{AiError, AiErrorReason, Result};
use crate::media::image::ImageRequest;
use crate::media::protocol::encode_uri_component;
use crate::protocols::{
    alibaba_images, cloudflare_workers_ai_images, google_images, google_interactions_images,
    meta_images, minimax_images,
    openai_images::{self, OpenAiImageField, OpenAiImageInput},
    xai_images, zai_images,
};
use crate::provider::{AuthSource, Provider};
use crate::secret::Secret;

const CLOUDFLARE_WORKERS_AI_ENV: &[&str] = &[
    "CLOUDFLARE_API_KEY",
    "CLOUDFLARE_WORKERS_AI_TOKEN",
    "CLOUDFLARE_API_TOKEN",
];

// ---------------------------------------------------------------------------
// OpenAI
// ---------------------------------------------------------------------------

/// OpenAI Images provider (`https://api.openai.com/v1`, `OPENAI_API_KEY`).
pub fn openai() -> Provider {
    openai_with_base_url(openai_images::DEFAULT_BASE_URL)
}

/// OpenAI Images provider targeting a custom `base_url`.
///
/// ChatGPT backend URLs (`https://chatgpt.com/...`) automatically switch image edits to JSON.
pub fn openai_with_base_url(base_url: impl Into<String>) -> Provider {
    let base_url = base_url.into();
    let image_api = if base_url.starts_with("https://chatgpt.com/") {
        openai_images::variant(
            None,
            OpenAiImageInput::JsonEdits,
            OpenAiImageField::ImageArray,
        )
    } else {
        openai_images::api()
    };
    Provider::builder("openai")
        .base_url(base_url)
        .auth(AuthSource::bearer_env(["OPENAI_API_KEY"]))
        .api(image_api)
        .build()
        .expect("openai image provider definition is valid")
}

// ---------------------------------------------------------------------------
// Google & Google Vertex
// ---------------------------------------------------------------------------

/// Google AI Studio Images provider (`https://generativelanguage.googleapis.com/v1beta`, `x-goog-api-key`).
pub fn google() -> Provider {
    Provider::builder("google")
        .base_url(google_images::DEFAULT_BASE_URL)
        .auth(AuthSource::header_env(
            "x-goog-api-key",
            [
                "GOOGLE_GENERATIVE_AI_API_KEY",
                "GEMINI_API_KEY",
                "GOOGLE_API_KEY",
            ],
        ))
        .api(google_images::api())
        .api(google_interactions_images::api())
        .build()
        .expect("google image provider definition is valid")
}

fn vertex_host(location: &str) -> String {
    if location == "global" {
        "aiplatform.googleapis.com".to_owned()
    } else if location == "eu" || location == "us" {
        format!("aiplatform.{location}.rep.googleapis.com")
    } else {
        format!("{location}-aiplatform.googleapis.com")
    }
}

/// Google Vertex AI Express Mode Images provider (`x-goog-api-key`).
pub fn google_vertex_with_api_key(api_key: impl Into<Secret>) -> Provider {
    Provider::builder("google-vertex")
        .metadata_key("vertex")
        .base_url("https://aiplatform.googleapis.com/v1/publishers/google")
        .auth(AuthSource::header("x-goog-api-key", api_key))
        .api(google_images::api())
        .api(google_interactions_images::api().with(|o| {
            o.base_url = Some("https://aiplatform.googleapis.com/v1beta1/locations/global".into());
        }))
        .build()
        .expect("google-vertex image provider definition is valid")
}

/// Google Vertex AI project Images provider authenticated with an OAuth Bearer access token.
pub fn google_vertex_for_project(
    project: impl AsRef<str>,
    location: impl AsRef<str>,
    access_token: impl Into<Secret>,
) -> Provider {
    let loc = location.as_ref();
    let proj = project.as_ref();
    let host = vertex_host(loc);
    let publisher =
        format!("https://{host}/v1beta1/projects/{proj}/locations/{loc}/publishers/google");
    let interactions = format!("https://{host}/v1beta1/projects/{proj}/locations/{loc}");
    Provider::builder("google-vertex")
        .metadata_key("vertex")
        .base_url(publisher)
        .auth(AuthSource::bearer(access_token))
        .api(google_images::api())
        .api(google_interactions_images::api().with(|o| {
            o.base_url = Some(interactions);
        }))
        .build()
        .expect("google-vertex image provider definition is valid")
}

// ---------------------------------------------------------------------------
// xAI
// ---------------------------------------------------------------------------

/// xAI Images provider (`https://api.x.ai/v1`, `XAI_API_KEY`).
pub fn xai() -> Provider {
    Provider::builder("xai")
        .base_url(xai_images::DEFAULT_BASE_URL)
        .auth(AuthSource::bearer_env(["XAI_API_KEY"]))
        .api(xai_images::api())
        .build()
        .expect("xai image provider definition is valid")
}

// ---------------------------------------------------------------------------
// OpenRouter
// ---------------------------------------------------------------------------

const OPENROUTER_IMAGE_RESOLUTIONS: &[&str] = &["512", "768", "1K", "1.5K", "2K", "4K"];

/// OpenRouter Images provider (`https://openrouter.ai/api/v1`, `OPENROUTER_API_KEY`).
pub fn openrouter() -> Provider {
    let sizing = Arc::new(|request: &ImageRequest| -> Option<Map<String, Value>> {
        let mut map = Map::new();
        if let Some(aspect) = &request.aspect {
            map.insert("aspect_ratio".into(), Value::String(aspect.clone()));
        }
        if let Some(res) = &request.resolution {
            let upper = res.to_ascii_uppercase();
            let mapped = match upper.as_str() {
                "0.5K" => "512",
                "0.75K" => "768",
                other => other,
            };
            if OPENROUTER_IMAGE_RESOLUTIONS.contains(&mapped) {
                map.insert("resolution".into(), Value::String(mapped.to_owned()));
            }
        }
        (!map.is_empty()).then_some(map)
    });
    Provider::builder("openrouter")
        .base_url("https://openrouter.ai/api/v1")
        .auth(AuthSource::bearer_env(["OPENROUTER_API_KEY"]))
        .api(openai_images::variant(
            Some(sizing),
            OpenAiImageInput::References,
            OpenAiImageField::ImageArray,
        ))
        .build()
        .expect("openrouter image provider definition is valid")
}

// ---------------------------------------------------------------------------
// Vercel AI Gateway
// ---------------------------------------------------------------------------

/// Vercel AI Gateway Images provider (`https://ai-gateway.vercel.sh/v1`).
pub fn vercel_ai_gateway() -> Provider {
    let sizing = Arc::new(|request: &ImageRequest| -> Option<Map<String, Value>> {
        let id = request.model.id();
        if !id.starts_with("spacexai/") && !id.starts_with("xai/") {
            return openai_images::pixel_size(request);
        }
        if request.aspect.is_none() && request.resolution.is_none() {
            return None;
        }
        let mut xai = Map::new();
        if let Some(aspect) = &request.aspect {
            xai.insert("aspect_ratio".into(), Value::String(aspect.clone()));
        }
        if let Some(res) = xai_images::resolution(request.resolution.as_deref()) {
            xai.insert("resolution".into(), Value::String(res.to_owned()));
        }
        let mut provider_options = Map::new();
        provider_options.insert("xai".into(), Value::Object(xai));
        let mut out = Map::new();
        out.insert("providerOptions".into(), Value::Object(provider_options));
        Some(out)
    });
    Provider::builder("vercel-ai-gateway")
        .base_url("https://ai-gateway.vercel.sh/v1")
        .auth(AuthSource::bearer_env([
            "AI_GATEWAY_API_KEY",
            "VERCEL_OIDC_TOKEN",
        ]))
        .api(openai_images::variant(
            Some(sizing),
            OpenAiImageInput::Edits,
            OpenAiImageField::ImageArray,
        ))
        .build()
        .expect("vercel-ai-gateway image provider definition is valid")
}

// ---------------------------------------------------------------------------
// Azure OpenAI
// ---------------------------------------------------------------------------

/// Azure OpenAI Images provider for a named resource (`api-key`, `api-version=v1`).
pub fn azure_for_resource(resource_name: impl AsRef<str>) -> Provider {
    let base_url = format!(
        "https://{}.openai.azure.com/openai/v1",
        resource_name.as_ref().trim()
    );
    Provider::builder("azure")
        .base_url(base_url)
        .query_param("api-version", "v1")
        .auth(AuthSource::header_env("api-key", ["AZURE_OPENAI_API_KEY"]))
        .api(openai_images::api())
        .build()
        .expect("azure image provider definition is valid")
}

/// Azure OpenAI deployment-based Images provider.
pub fn azure_for_deployment(
    resource_name: impl AsRef<str>,
    deployment: impl AsRef<str>,
) -> Provider {
    let base_url = format!(
        "https://{}.openai.azure.com/openai/deployments/{}",
        resource_name.as_ref().trim(),
        deployment.as_ref().trim()
    );
    Provider::builder("azure")
        .base_url(base_url)
        .query_param("api-version", "v1")
        .auth(AuthSource::header_env("api-key", ["AZURE_OPENAI_API_KEY"]))
        .api(openai_images::api())
        .build()
        .expect("azure image provider definition is valid")
}

/// Azure OpenAI Images provider with an explicit `base_url`.
pub fn azure_with_base_url(base_url: impl Into<String>) -> Provider {
    let base_url = base_url.into();
    let is_azure_host = url::Url::parse(&base_url)
        .ok()
        .and_then(|u| u.host_str().map(|h| h.ends_with(".openai.azure.com")))
        .unwrap_or(false);
    let trimmed = base_url.trim_end_matches('/');
    let mut builder = Provider::builder("azure")
        .auth(AuthSource::header_env("api-key", ["AZURE_OPENAI_API_KEY"]));
    if is_azure_host {
        builder = builder
            .base_url(format!("{trimmed}/v1"))
            .query_param("api-version", "v1");
    } else {
        builder = builder.base_url(trimmed);
    }
    builder
        .api(openai_images::api())
        .build()
        .expect("azure image provider definition is valid")
}

// ---------------------------------------------------------------------------
// DeepInfra & DigitalOcean
// ---------------------------------------------------------------------------

/// DeepInfra Images provider (`https://api.deepinfra.com/v1/openai`, singular `image` upload field).
pub fn deepinfra() -> Provider {
    deepinfra_with_base_url("https://api.deepinfra.com/v1/openai")
}

/// DeepInfra Images provider targeting a custom `base_url` (appending `/openai` if absent).
pub fn deepinfra_with_base_url(base_url: impl Into<String>) -> Provider {
    let raw = base_url.into();
    let trimmed = raw.trim_end_matches('/');
    let resolved = if trimmed.ends_with("/openai") {
        trimmed.to_owned()
    } else {
        format!("{trimmed}/openai")
    };
    Provider::builder("deepinfra")
        .base_url(resolved)
        .auth(AuthSource::bearer_env(["DEEPINFRA_API_KEY"]))
        .api(openai_images::variant(
            None,
            OpenAiImageInput::Edits,
            OpenAiImageField::Image,
        ))
        .build()
        .expect("deepinfra image provider definition is valid")
}

/// DigitalOcean Images provider (`https://inference.do-ai.run/v1`).
pub fn digitalocean() -> Provider {
    Provider::builder("digitalocean")
        .base_url("https://inference.do-ai.run/v1")
        .auth(AuthSource::bearer_env([
            "DIGITALOCEAN_ACCESS_TOKEN",
            "DIGITALOCEAN_API_KEY",
            "DO_INFERENCE_API_KEY",
        ]))
        .api(openai_images::api())
        .build()
        .expect("digitalocean image provider definition is valid")
}

// ---------------------------------------------------------------------------
// Alibaba Model Studio
// ---------------------------------------------------------------------------

fn alibaba_regional_host(region: &str) -> Option<&'static str> {
    match region {
        "ap-southeast-1" => Some("dashscope-intl.aliyuncs.com"),
        "cn-beijing" => Some("dashscope.aliyuncs.com"),
        "cn-hongkong" => Some("cn-hongkong.dashscope.aliyuncs.com"),
        "us-east-1" => Some("dashscope-us.aliyuncs.com"),
        _ => None,
    }
}

/// Alibaba Model Studio Images provider for a shared region (`ap-southeast-1`, `cn-beijing`, `cn-hongkong`, `us-east-1`).
pub fn alibaba_for_region(region: impl AsRef<str>) -> Provider {
    let region = region.as_ref();
    let host = alibaba_regional_host(region);
    build_alibaba(
        host.map(|h| format!("https://{h}/api/v1")),
        host.is_none()
            .then(|| format!("Alibaba region {region} requires workspaceID or baseURL")),
    )
}

/// Alibaba Model Studio Images provider for a dedicated workspace.
pub fn alibaba_for_workspace(region: impl AsRef<str>, workspace_id: impl AsRef<str>) -> Provider {
    let host = format!(
        "{}.{}.maas.aliyuncs.com",
        workspace_id.as_ref(),
        region.as_ref()
    );
    build_alibaba(Some(format!("https://{host}/api/v1")), None)
}

/// Alibaba Model Studio Images provider with an explicit complete `base_url` (including `/api/v1`).
pub fn alibaba_with_base_url(base_url: impl Into<String>) -> Provider {
    build_alibaba(Some(base_url.into()), None)
}

fn build_alibaba(image_base: Option<String>, config_error: Option<String>) -> Provider {
    let image_api = alibaba_images::api().with(|o| {
        o.base_url = image_base;
        o.config_error = config_error;
    });
    Provider::builder("alibaba")
        .auth(AuthSource::bearer_env([
            "DASHSCOPE_API_KEY",
            "ALIBABA_API_KEY",
        ]))
        .api(image_api)
        .build()
        .expect("alibaba image provider definition is valid")
}

// ---------------------------------------------------------------------------
// Cloudflare Workers AI
// ---------------------------------------------------------------------------

/// Derive the Run API (`/ai/run`) base URL from either an `account_id` or a `/ai/v1` `base_url`.
pub fn cloudflare_workers_ai_run_base_url(
    account_id: Option<&str>,
    base_url: Option<&str>,
) -> Result<String> {
    let base = match (base_url, account_id) {
        (Some(url), _) => url.to_owned(),
        (None, Some(account)) => format!(
            "https://api.cloudflare.com/client/v4/accounts/{}/ai/v1",
            encode_uri_component(account)
        ),
        (None, None) => {
            return Err(AiError::new(AiErrorReason::ProviderConfiguration {
                message:
                    "CloudflareWorkersAI.configure requires accountId unless baseURL is supplied"
                        .into(),
                provider: "cloudflare-workers-ai".into(),
            }));
        }
    };
    let trimmed = base.trim_end_matches('/');
    let Some(prefix) = trimmed.strip_suffix("/ai/v1") else {
        return Err(AiError::new(AiErrorReason::ProviderConfiguration {
            message: "CloudflareWorkersAI needs accountId or a baseURL ending in /ai/v1 to derive the Run API base".into(),
            provider: "cloudflare-workers-ai".into(),
        }));
    };
    Ok(format!("{prefix}/ai/run"))
}

/// Cloudflare Workers AI Images provider for `account_id`.
pub fn cloudflare_workers_ai_for_account(account_id: impl AsRef<str>) -> Provider {
    let run = cloudflare_workers_ai_run_base_url(Some(account_id.as_ref()), None);
    build_cloudflare(run)
}

/// Cloudflare Workers AI Images provider from an explicit `/ai/v1` `base_url`.
pub fn cloudflare_workers_ai_with_base_url(base_url: impl AsRef<str>) -> Provider {
    let run = cloudflare_workers_ai_run_base_url(None, Some(base_url.as_ref()));
    build_cloudflare(run)
}

fn build_cloudflare(run_base: Result<String>) -> Provider {
    let image_api = cloudflare_workers_ai_images::api().with(|o| match run_base {
        Ok(url) => o.base_url = Some(url),
        Err(err) => o.config_error = Some(err.message().to_owned()),
    });
    Provider::builder("cloudflare-workers-ai")
        .auth(AuthSource::bearer_env(
            CLOUDFLARE_WORKERS_AI_ENV.iter().copied(),
        ))
        .api(image_api)
        .build()
        .expect("cloudflare-workers-ai image provider definition is valid")
}

// ---------------------------------------------------------------------------
// Meta, MiniMax, Z.ai
// ---------------------------------------------------------------------------

/// Meta Images provider (`https://api.meta.ai/v1`, `META_API_KEY`).
pub fn meta() -> Provider {
    Provider::builder("meta")
        .base_url(meta_images::DEFAULT_BASE_URL)
        .auth(AuthSource::bearer_env(["META_API_KEY"]))
        .api(meta_images::api())
        .build()
        .expect("meta image provider definition is valid")
}

/// MiniMax Images provider (`https://api.minimax.io/v1`, `MINIMAX_API_KEY`).
pub fn minimax() -> Provider {
    Provider::builder("minimax")
        .base_url(minimax_images::DEFAULT_BASE_URL)
        .auth(AuthSource::bearer_env(["MINIMAX_API_KEY"]))
        .api(minimax_images::api())
        .build()
        .expect("minimax image provider definition is valid")
}

/// Z.ai Images provider (`https://api.z.ai/api/paas/v4`, `ZAI_API_KEY`).
pub fn zai() -> Provider {
    Provider::builder("zai")
        .base_url(zai_images::DEFAULT_BASE_URL)
        .auth(AuthSource::bearer_env(["ZAI_API_KEY"]))
        .api(zai_images::api())
        .build()
        .expect("zai image provider definition is valid")
}
