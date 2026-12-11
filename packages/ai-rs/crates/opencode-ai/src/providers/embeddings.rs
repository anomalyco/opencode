//! Embedding provider constructors covering every `@opencode/ai` embedding provider.
//!
//! Mirrors the `/embeddings` entrypoints in `packages/ai/src/providers/*/embeddings.ts`.

use std::collections::BTreeMap;
use std::sync::Arc;

use crate::error::{AiError, AiErrorReason, Result};
use crate::protocols::{
    google_embed_content, google_vertex_embed_content, google_vertex_predict_embeddings,
    openai_embeddings,
};
use crate::provider::{AuthSource, Model, ModelDefinition, Provider};
use crate::secret::Secret;

/// OpenAI embedding provider (`https://api.openai.com/v1`, `OPENAI_API_KEY`).
pub fn openai() -> Provider {
    Provider::builder("openai")
        .base_url(openai_embeddings::DEFAULT_BASE_URL)
        .auth(AuthSource::bearer_env(["OPENAI_API_KEY"]))
        .api(openai_embeddings::api())
        .build()
        .expect("openai embedding provider is valid")
}

/// OpenAI-compatible embedding provider targeting `base_url` (reuses [`crate::providers::openai_compatible::provider`]).
#[cfg(feature = "openai-compatible")]
pub fn openai_compatible(base_url: impl Into<String>) -> Provider {
    crate::providers::openai_compatible::provider(base_url)
}

/// OpenAI-compatible embedding provider with an explicit diagnostic/metadata provider ID.
#[cfg(feature = "openai-compatible")]
pub fn openai_compatible_with_id(id: impl Into<String>, base_url: impl Into<String>) -> Provider {
    crate::providers::openai_compatible::provider_with_id(id, base_url)
}

/// OpenCode embedding provider (reuses [`crate::providers::opencode::provider`]).
#[cfg(feature = "opencode")]
pub fn opencode() -> Provider {
    crate::providers::opencode::provider()
}

/// Google Gemini embedding provider (`batchEmbedContents`, `x-goog-api-key`).
pub fn google() -> Provider {
    Provider::builder("google")
        .base_url(google_embed_content::DEFAULT_BASE_URL)
        .auth(AuthSource::header_env(
            "x-goog-api-key",
            [
                "GOOGLE_GENERATIVE_AI_API_KEY",
                "GEMINI_API_KEY",
                "GOOGLE_API_KEY",
            ],
        ))
        .api(google_embed_content::api())
        .build()
        .expect("google embedding provider is valid")
}

/// Cohere embedding provider via Cohere's OpenAI-compatible endpoint (`COHERE_API_KEY`).
pub fn cohere() -> Provider {
    Provider::builder("cohere")
        .base_url("https://api.cohere.ai/compatibility/v1")
        .auth(AuthSource::bearer_env(["COHERE_API_KEY"]))
        .api(openai_embeddings::api())
        .build()
        .expect("cohere embedding provider is valid")
}

/// OpenRouter embedding provider (`https://openrouter.ai/api/v1`, `OPENROUTER_API_KEY`).
pub fn openrouter() -> Provider {
    Provider::builder("openrouter")
        .base_url("https://openrouter.ai/api/v1")
        .auth(AuthSource::bearer_env(["OPENROUTER_API_KEY"]))
        .api(openai_embeddings::api())
        .build()
        .expect("openrouter embedding provider is valid")
}

/// Vercel AI Gateway embedding provider (`https://ai-gateway.vercel.sh/v1`).
pub fn vercel_ai_gateway() -> Provider {
    Provider::builder("vercel-ai-gateway")
        .base_url("https://ai-gateway.vercel.sh/v1")
        .auth(AuthSource::bearer_env([
            "AI_GATEWAY_API_KEY",
            "VERCEL_OIDC_TOKEN",
        ]))
        .api(openai_embeddings::api())
        .build()
        .expect("vercel-ai-gateway embedding provider is valid")
}

/// DeepInfra embedding provider (`https://api.deepinfra.com/v1/openai`, `DEEPINFRA_API_KEY`).
pub fn deepinfra() -> Provider {
    deepinfra_with_base_url("https://api.deepinfra.com/v1/openai")
}

/// DeepInfra embedding provider with a custom base URL (appends `/openai` when absent).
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
        .api(openai_embeddings::api())
        .build()
        .expect("deepinfra embedding provider is valid")
}

/// Fireworks AI embedding provider (`https://api.fireworks.ai/inference/v1`, `FIREWORKS_API_KEY`).
pub fn fireworks() -> Provider {
    Provider::builder("fireworks")
        .base_url("https://api.fireworks.ai/inference/v1")
        .auth(AuthSource::bearer_env(["FIREWORKS_API_KEY"]))
        .api(openai_embeddings::api())
        .build()
        .expect("fireworks embedding provider is valid")
}

/// DigitalOcean embedding provider (`https://inference.do-ai.run/v1`).
pub fn digitalocean() -> Provider {
    Provider::builder("digitalocean")
        .base_url("https://inference.do-ai.run/v1")
        .auth(AuthSource::bearer_env([
            "DIGITALOCEAN_ACCESS_TOKEN",
            "DIGITALOCEAN_API_KEY",
            "DO_INFERENCE_API_KEY",
        ]))
        .api(openai_embeddings::api())
        .build()
        .expect("digitalocean embedding provider is valid")
}

/// Settings for Alibaba Cloud Model Studio embeddings.
#[derive(Debug, Clone, Default)]
pub struct AlibabaEmbeddingSettings {
    pub region: Option<String>,
    pub workspace_id: Option<String>,
    pub base_url: Option<String>,
    pub api_key: Option<Secret>,
}

impl AlibabaEmbeddingSettings {
    pub fn region(region: impl Into<String>) -> Self {
        Self {
            region: Some(region.into()),
            ..Self::default()
        }
    }

    pub fn base_url(base_url: impl Into<String>) -> Self {
        Self {
            base_url: Some(base_url.into()),
            ..Self::default()
        }
    }

    pub fn workspace_id(mut self, workspace_id: impl Into<String>) -> Self {
        self.workspace_id = Some(workspace_id.into());
        self
    }

    pub fn api_key(mut self, key: impl Into<Secret>) -> Self {
        self.api_key = Some(key.into());
        self
    }
}

/// Alibaba Cloud Model Studio embedding provider (`DASHSCOPE_API_KEY` / `ALIBABA_API_KEY`).
pub fn alibaba(settings: AlibabaEmbeddingSettings) -> Result<Provider> {
    let base_url = if let Some(explicit) = settings.base_url {
        explicit
    } else if let Some(region) = settings.region.as_deref() {
        let host = if let Some(ws) = settings.workspace_id.as_deref() {
            format!("{ws}.{region}.maas.aliyuncs.com")
        } else {
            match region {
                "ap-southeast-1" => "dashscope-intl.aliyuncs.com".to_owned(),
                "cn-beijing" => "dashscope.aliyuncs.com".to_owned(),
                "cn-hongkong" => "cn-hongkong.dashscope.aliyuncs.com".to_owned(),
                "us-east-1" => "dashscope-us.aliyuncs.com".to_owned(),
                _ => {
                    return Err(AiError::new(AiErrorReason::ProviderConfiguration {
                        message: format!("Alibaba region {region} requires workspaceID or baseURL"),
                        provider: "alibaba".into(),
                    }));
                }
            }
        };
        format!("https://{host}/compatible-mode/v1")
    } else {
        return Err(AiError::new(AiErrorReason::ProviderConfiguration {
            message: "Alibaba requires region or baseURL".into(),
            provider: "alibaba".into(),
        }));
    };

    let auth = match settings.api_key {
        Some(key) => AuthSource::bearer(key),
        None => AuthSource::bearer_env(["DASHSCOPE_API_KEY", "ALIBABA_API_KEY"]),
    };

    Provider::builder("alibaba")
        .base_url(base_url)
        .auth(auth)
        .api(openai_embeddings::api())
        .build()
}

/// Settings for Azure OpenAI embeddings.
#[derive(Debug, Clone, Default)]
pub struct AzureEmbeddingSettings {
    pub resource_name: Option<String>,
    pub base_url: Option<String>,
    pub api_version: Option<String>,
    pub query_params: BTreeMap<String, String>,
    pub use_deployment_based_urls: bool,
    pub api_key: Option<Secret>,
}

impl AzureEmbeddingSettings {
    pub fn resource(resource_name: impl Into<String>) -> Self {
        Self {
            resource_name: Some(resource_name.into()),
            ..Self::default()
        }
    }

    pub fn base_url(base_url: impl Into<String>) -> Self {
        Self {
            base_url: Some(base_url.into()),
            ..Self::default()
        }
    }

    pub fn api_version(mut self, version: impl Into<String>) -> Self {
        self.api_version = Some(version.into());
        self
    }

    pub fn use_deployment_based_urls(mut self, enabled: bool) -> Self {
        self.use_deployment_based_urls = enabled;
        self
    }

    pub fn query_param(mut self, name: impl Into<String>, value: impl Into<String>) -> Self {
        self.query_params.insert(name.into(), value.into());
        self
    }

    pub fn api_key(mut self, key: impl Into<Secret>) -> Self {
        self.api_key = Some(key.into());
        self
    }
}

/// Azure OpenAI embedding provider (`api-key` header, `AZURE_OPENAI_API_KEY`).
pub fn azure(settings: AzureEmbeddingSettings) -> Result<Provider> {
    let root = match (&settings.base_url, &settings.resource_name) {
        (Some(url), _) => url.trim_end_matches('/').to_owned(),
        (None, Some(resource)) if !resource.trim().is_empty() => {
            format!("https://{}.openai.azure.com/openai", resource.trim())
        }
        _ => {
            return Err(AiError::new(AiErrorReason::ProviderConfiguration {
                message: "Azure requires resourceName or baseURL".into(),
                provider: "azure".into(),
            }));
        }
    };

    let is_proxy = settings.base_url.as_deref().is_some_and(|u| {
        !url::Url::parse(u)
            .ok()
            .and_then(|p| p.host_str().map(|h| h.ends_with(".openai.azure.com")))
            .unwrap_or(false)
    });

    let mut query = BTreeMap::new();
    if !is_proxy || settings.use_deployment_based_urls {
        query.insert(
            "api-version".into(),
            settings.api_version.unwrap_or_else(|| "v1".into()),
        );
    }
    query.extend(settings.query_params);

    let auth = match settings.api_key {
        Some(key) => AuthSource::header("api-key", key),
        None => AuthSource::header_env("api-key", ["AZURE_OPENAI_API_KEY"]),
    };

    let api = openai_embeddings::api().with(|o| {
        o.query = query;
        if settings.use_deployment_based_urls {
            let root = root.clone();
            o.base_url_fn = Some(Arc::new(move |model_id| {
                Ok(format!("{root}/deployments/{model_id}"))
            }));
        } else if is_proxy {
            o.base_url = Some(root.clone());
        } else {
            o.base_url = Some(format!("{root}/v1"));
        }
    });

    Provider::builder("azure").auth(auth).api(api).build()
}

/// Settings for Google Vertex AI embeddings (`:predict` and `:embedContent`).
#[derive(Debug, Clone, Default)]
pub struct GoogleVertexEmbeddingSettings {
    pub project: Option<String>,
    pub location: Option<String>,
    pub base_url: Option<String>,
    /// Express Mode API key (`x-goog-api-key`). Mutually exclusive with `access_token`.
    pub api_key: Option<Secret>,
    /// OAuth bearer access token (`Authorization: Bearer`). Mutually exclusive with `api_key`.
    pub access_token: Option<Secret>,
}

impl GoogleVertexEmbeddingSettings {
    pub fn api_key(mut self, key: impl Into<Secret>) -> Self {
        self.api_key = Some(key.into());
        self
    }

    pub fn access_token(mut self, token: impl Into<Secret>) -> Self {
        self.access_token = Some(token.into());
        self
    }

    pub fn project(mut self, project: impl Into<String>) -> Self {
        self.project = Some(project.into());
        self
    }

    pub fn location(mut self, location: impl Into<String>) -> Self {
        self.location = Some(location.into());
        self
    }

    pub fn base_url(mut self, base_url: impl Into<String>) -> Self {
        self.base_url = Some(base_url.into());
        self
    }
}

const VERTEX_EXPRESS_BASE_URL: &str = "https://aiplatform.googleapis.com/v1/publishers/google";

fn vertex_host(location: &str) -> String {
    match location {
        "global" => "aiplatform.googleapis.com".to_owned(),
        "eu" | "us" => format!("aiplatform.{location}.rep.googleapis.com"),
        other => format!("{other}-aiplatform.googleapis.com"),
    }
}

fn first_env(names: &[&str]) -> Option<String> {
    names
        .iter()
        .find_map(|name| std::env::var(name).ok().filter(|v| !v.trim().is_empty()))
}

fn vertex_config_error(message: impl Into<String>) -> AiError {
    AiError::new(AiErrorReason::ProviderConfiguration {
        message: message.into(),
        provider: "google-vertex".into(),
    })
}

/// Build the Google Vertex AI embedding [`Provider`] serving both `:predict` and `:embedContent`.
///
/// Mirrors `packages/ai/src/providers/google-vertex.ts`:
/// - `google-vertex-predict-embeddings` is the default embedding API (`max_values = 1` for
///   `gemini-embedding-001*`, `250` otherwise).
/// - `google-vertex-embed-content` serves multimodal `gemini-embedding-2*` (one value per request)
///   and rejects Express Mode API keys unless `base_url` is set.
pub fn google_vertex(settings: GoogleVertexEmbeddingSettings) -> Result<Provider> {
    if settings.api_key.is_some() && settings.access_token.is_some() {
        return Err(vertex_config_error(
            "Google Vertex apiKey cannot be combined with accessToken or auth",
        ));
    }

    let explicit_project_or_location = settings.project.is_some() || settings.location.is_some();
    let region = settings
        .location
        .clone()
        .or_else(|| {
            first_env(&[
                "GOOGLE_VERTEX_LOCATION",
                "GOOGLE_CLOUD_LOCATION",
                "VERTEX_LOCATION",
            ])
        })
        .unwrap_or_else(|| "global".to_owned());
    let project = settings.project.clone().or_else(|| {
        first_env(&[
            "GOOGLE_VERTEX_PROJECT",
            "GOOGLE_CLOUD_PROJECT",
            "GCP_PROJECT",
            "GCLOUD_PROJECT",
        ])
    });

    // Same precedence as Google's Gen AI SDK: explicit project or location selects OAuth,
    // so an ambient GOOGLE_VERTEX_API_KEY does not replace it.
    let resolved_key: Option<Secret> = if settings.access_token.is_some() {
        None
    } else if let Some(ref key) = settings.api_key {
        Some(key.clone())
    } else if explicit_project_or_location {
        None
    } else {
        first_env(&["GOOGLE_VERTEX_API_KEY"]).map(Secret::new)
    };

    let is_express = resolved_key.is_some();
    let express_non_empty = resolved_key
        .as_ref()
        .is_some_and(|k| !k.expose().trim().is_empty());

    let auth = if let Some(ref key) = resolved_key {
        AuthSource::header("x-goog-api-key", key.clone())
    } else if let Some(ref token) = settings.access_token {
        AuthSource::bearer(token.clone())
    } else {
        AuthSource::header_env("x-goog-api-key", ["GOOGLE_VERTEX_API_KEY"])
    };

    let base_url_override = settings.base_url.clone();
    let publisher_resolver = {
        let base_url_override = base_url_override.clone();
        let region = region.clone();
        let project = project.clone();
        Arc::new(move |model_id: &str| -> Result<String> {
            let tuned = model_id.starts_with("endpoints/");
            if is_express && tuned {
                return Err(vertex_config_error(
                    "Google Vertex tuned models do not support Express Mode API keys",
                ));
            }
            if let Some(ref explicit) = base_url_override {
                return Ok(explicit.clone());
            }
            if express_non_empty {
                return Ok(VERTEX_EXPRESS_BASE_URL.to_owned());
            }
            let Some(ref proj) = project else {
                return Err(vertex_config_error(
                    "Google Vertex requires a project when baseURL is not configured",
                ));
            };
            let suffix = if tuned { "" } else { "/publishers/google" };
            Ok(format!(
                "https://{}/v1beta1/projects/{proj}/locations/{region}{suffix}",
                vertex_host(&region)
            ))
        })
    };

    let embed_content_resolver = {
        let publisher = publisher_resolver.clone();
        let has_explicit_base = base_url_override.is_some();
        Arc::new(move |model_id: &str| -> Result<String> {
            let tuned = model_id.starts_with("endpoints/");
            if is_express && !has_explicit_base && !tuned {
                return Err(vertex_config_error(
                    "Google Vertex embedContent does not support Express Mode API keys; use project credentials",
                ));
            }
            publisher(model_id)
        })
    };

    let predict_api = google_vertex_predict_embeddings::api().with(|o| {
        o.base_url_fn = Some(publisher_resolver);
        o.max_values = Some(Arc::new(|model_id| {
            Some(if model_id.starts_with("gemini-embedding-001") {
                1
            } else {
                google_vertex_predict_embeddings::MAX_INSTANCES
            })
        }));
    });

    let embed_content_api = google_vertex_embed_content::api().with(|o| {
        o.base_url_fn = Some(embed_content_resolver);
    });

    Provider::builder("google-vertex")
        .metadata_key("vertex")
        .auth(auth)
        .api(predict_api)
        .api(embed_content_api)
        .build()
}

/// Convenience entrypoint mirroring `packages/ai/src/providers/google-vertex/embeddings.ts`:
/// selects `google-vertex-embed-content` for `gemini-embedding-2*` and
/// `google-vertex-predict-embeddings` for all other models.
pub fn google_vertex_model(
    model_id: impl Into<String>,
    settings: GoogleVertexEmbeddingSettings,
) -> Result<Model> {
    let id = model_id.into();
    let api_name = if id.starts_with("gemini-embedding-2") {
        "google-vertex-embed-content"
    } else {
        "google-vertex-predict-embeddings"
    };
    google_vertex(settings)?.embedding_with(id, ModelDefinition::api(api_name))
}
