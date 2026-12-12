//! Azure OpenAI & Azure AI Foundry provider.
//!
//! Port of `packages/ai/src/providers/azure.ts` and `azure/{chat,responses,messages,images,embeddings}.ts`.

use std::collections::BTreeMap;
use std::sync::Arc;

use crate::error::{AiError, AiErrorReason, Result};
use crate::protocols::shared::{openai_default_options, openai_responses_default_options};
use crate::protocols::{anthropic_messages, openai_chat, openai_responses};
use crate::provider::{AuthSource, Provider};
use crate::schema::options::{HttpOptions, NativeOptions};
use crate::secret::Secret;

define_provider_handle! {
    /// Typed Azure OpenAI & Azure AI Foundry provider handle serving Responses (default),
    /// Chat Completions, Foundry Anthropic Messages, images, and embeddings.
    pub struct Azure;
}
impl_provider_language!(Azure);
impl_provider_named_api!(
    Azure,
    responses,
    crate::api::ApiKind::Language,
    "responses",
    "Build an Azure OpenAI Responses model."
);
impl_provider_named_api!(
    Azure,
    chat,
    crate::api::ApiKind::Language,
    "chat-completions",
    "Build an Azure Chat Completions model."
);
impl_provider_named_api!(
    Azure,
    messages,
    crate::api::ApiKind::Language,
    "messages",
    "Build an Azure Foundry Anthropic Messages model."
);
impl_provider_image!(Azure);
impl_provider_embedding!(Azure);

impl Azure {
    /// Start building an Azure provider. Requires either `.resource_name(...)` or `.base_url(...)`.
    pub fn builder() -> AzureBuilder {
        AzureBuilder::default()
    }

    /// Start building an Azure provider targeting `https://<resource_name>.openai.azure.com/openai`
    /// (and `https://<resource_name>.services.ai.azure.com/anthropic/v1` for Foundry Anthropic routes).
    pub fn resource(resource_name: impl Into<String>) -> AzureBuilder {
        Self::builder().resource_name(resource_name)
    }

    /// Start building an Azure provider targeting an explicit `base_url` (for Azure OpenAI or
    /// Foundry `/models` proxies).
    pub fn from_base_url(base_url: impl Into<String>) -> AzureBuilder {
        Self::builder().base_url(base_url)
    }
}

#[derive(Clone, Default)]
enum AzureKey {
    #[default]
    Environment,
    Explicit(Secret),
    Disabled,
}

/// Hand-written builder for the Azure provider.
#[derive(Default)]
pub struct AzureBuilder {
    resource_name: Option<String>,
    base_url: Option<String>,
    api_key: AzureKey,
    api_version: Option<String>,
    query_params: BTreeMap<String, String>,
    use_deployment_based_urls: bool,
    headers: BTreeMap<String, String>,
    http: HttpOptions,
    native_defaults: NativeOptions,
}

impl AzureBuilder {
    /// Azure OpenAI resource name (builds `https://<resource>.openai.azure.com/openai`).
    pub fn resource_name(mut self, name: impl Into<String>) -> Self {
        self.resource_name = Some(name.into());
        self
    }

    /// Explicit base URL (e.g. `https://<resource>.services.ai.azure.com/models` or a gateway URL).
    pub fn base_url(mut self, base_url: impl Into<String>) -> Self {
        self.base_url = Some(base_url.into());
        self
    }

    /// Set an explicit Azure API key (otherwise reads `AZURE_OPENAI_API_KEY` on each request).
    pub fn api_key(mut self, key: impl Into<Secret>) -> Self {
        let secret = key.into();
        if !secret.expose().is_empty() {
            self.api_key = AzureKey::Explicit(secret);
        }
        self
    }

    /// Keep caller-provided authorization instead of looking up a key. A request key still wins.
    pub fn no_auth(mut self) -> Self {
        self.api_key = AzureKey::Disabled;
        self
    }

    /// Override the `api-version` query parameter sent to Azure OpenAI hosts (defaults to `"v1"`).
    pub fn api_version(mut self, version: impl Into<String>) -> Self {
        self.api_version = Some(version.into());
        self
    }

    /// Add an extra query parameter forwarded on every request.
    pub fn query_param(mut self, name: impl Into<String>, value: impl Into<String>) -> Self {
        self.query_params.insert(name.into(), value.into());
        self
    }

    /// Route requests to `<root>/deployments/<model_id>` instead of `<root>/v1`.
    pub fn use_deployment_based_urls(mut self, enabled: bool) -> Self {
        self.use_deployment_based_urls = enabled;
        self
    }

    /// Add a default HTTP header sent on every request.
    pub fn header(mut self, name: impl Into<String>, value: impl Into<String>) -> Self {
        self.headers
            .insert(name.into().to_ascii_lowercase(), value.into());
        self
    }

    /// Merge HTTP transport options (headers, timeouts, raw JSON body overlay).
    pub fn http(mut self, http: HttpOptions) -> Self {
        self.http = self.http.merge(&http);
        self
    }

    /// Finalize the Azure [`Provider`].
    ///
    /// Fails with [`AiErrorReason::ProviderConfiguration`] if neither `resource_name` nor `base_url` is set.
    pub fn build(self) -> Result<Azure> {
        let base_url = self
            .base_url
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty());
        let resource_name = self
            .resource_name
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty());

        let root = match (base_url, resource_name) {
            (Some(u), _) => u.trim_end_matches('/').to_owned(),
            (None, Some(r)) => format!("https://{r}.openai.azure.com/openai"),
            (None, None) => {
                return Err(AiError::new(
                    AiErrorReason::ProviderConfiguration {
                        provider: "azure".into(),
                    },
                    "Azure requires resourceName or baseURL",
                ));
            }
        };

        let is_proxy = base_url.is_some_and(|u| {
            !url::Url::parse(u)
                .ok()
                .and_then(|parsed| parsed.host_str().map(|h| h.ends_with(".openai.azure.com")))
                .unwrap_or(false)
        });

        let mut openai_query = BTreeMap::new();
        openai_query.insert(
            "api-version".into(),
            self.api_version.unwrap_or_else(|| "v1".into()),
        );
        openai_query.extend(self.query_params.clone());

        let openai_auth = azure_header_auth("api-key", self.api_key.clone());
        let messages_auth = azure_header_auth("x-api-key", self.api_key.clone());

        enum AzureRouting {
            Deployments {
                root: String,
                query: BTreeMap<String, String>,
            },
            Proxy {
                root: String,
                query: BTreeMap<String, String>,
            },
            StandardV1 {
                root: String,
                query: BTreeMap<String, String>,
            },
        }

        impl AzureRouting {
            fn apply(&self, overrides: &mut crate::api::ApiOverrides) {
                match self {
                    Self::Deployments { root, query } => {
                        let root_clone = root.clone();
                        overrides.base_url_fn = Some(Arc::new(move |model_id| {
                            Ok(format!("{root_clone}/deployments/{model_id}"))
                        }));
                        overrides.query = query.clone();
                    }
                    Self::Proxy { root, query } => {
                        overrides.base_url = Some(root.clone());
                        overrides.query = query.clone();
                    }
                    Self::StandardV1 { root, query } => {
                        overrides.base_url = Some(format!("{root}/v1"));
                        overrides.query = query.clone();
                    }
                }
            }
        }

        let routing = if self.use_deployment_based_urls {
            AzureRouting::Deployments {
                root: root.clone(),
                query: openai_query,
            }
        } else if is_proxy {
            AzureRouting::Proxy {
                root: root.clone(),
                query: self.query_params.clone(),
            }
        } else {
            AzureRouting::StandardV1 {
                root: root.clone(),
                query: openai_query,
            }
        };

        let responses_api = openai_responses::api().with(|o| {
            routing.apply(o);
            o.auth = Some(openai_auth.clone());
            o.native_defaults_fn = Some(Arc::new(openai_responses_default_options));
        });

        let chat_api = openai_chat::api().with(|o| {
            routing.apply(o);
            o.auth = Some(openai_auth);
            o.native_defaults_fn = Some(Arc::new(openai_default_options));
            o.capabilities.affinity = Some(true);
        });

        let messages_base_url = match (base_url, resource_name) {
            (Some(u), _) => u.trim_end_matches('/').to_owned(),
            (None, Some(r)) => format!("https://{r}.services.ai.azure.com/anthropic/v1"),
            (None, None) => unreachable!("validated above"),
        };
        let messages_api = anthropic_messages::api().with(|o| {
            o.base_url = Some(messages_base_url);
            o.query = self.query_params.clone();
            o.auth = Some(messages_auth);
            // Azure's Anthropic endpoint takes no cache markers.
            o.capabilities.explicit_cache = None;
        });

        let mut pb = Provider::builder("azure")
            .http(self.http)
            .native_defaults(self.native_defaults)
            .api(responses_api)
            .api(chat_api)
            .api(messages_api);

        #[cfg(feature = "image")]
        {
            let image_auth = azure_header_auth("api-key", self.api_key.clone());
            let image_api = crate::protocols::openai_images::api().with(|o| {
                routing.apply(o);
                o.auth = Some(image_auth);
            });
            pb = pb.api(image_api);
        }

        #[cfg(feature = "embedding")]
        {
            let embedding_auth = azure_header_auth("api-key", self.api_key);
            let embedding_api = crate::protocols::openai_embeddings::api().with(|o| {
                routing.apply(o);
                o.auth = Some(embedding_auth);
            });
            pb = pb.api(embedding_api);
        }

        for (k, v) in self.headers {
            pb = pb.header(k, v);
        }

        pb.build().map(Azure::from_provider)
    }
}

/// Azure authentication: strips any stale `authorization` header and sets `api-key` (OpenAI)
/// or `x-api-key` (Anthropic on Foundry), honoring per-request `request.api_key` overrides.
fn azure_header_auth(header: &'static str, configured: AzureKey) -> AuthSource {
    AuthSource::custom(move |request, override_key| {
        let raw = if let Some(key) = override_key {
            crate::provider::validate_explicit_key("azure", key)?.to_owned()
        } else if matches!(configured, AzureKey::Disabled) {
            return Ok(());
        } else if let AzureKey::Explicit(key) = &configured {
            crate::provider::validate_explicit_key("azure", key)?.to_owned()
        } else {
            std::env::var("AZURE_OPENAI_API_KEY")
                .ok()
                .filter(|v| !v.trim().is_empty())
                .ok_or_else(|| {
                    missing_azure_key(
                        "Missing API key for provider `azure` (checked: AZURE_OPENAI_API_KEY)",
                    )
                })?
        };
        request.headers.remove("authorization");
        request.set_header(header, raw);
        Ok(())
    })
}

fn missing_azure_key(message: impl Into<String>) -> AiError {
    AiError::new(AiErrorReason::Authentication, message.into())
        .with_code(Some("missing_azure_api_key".into()))
}

#[test]
fn caller_authorization_is_replaced_only_by_an_actual_key() {
    let azure = Azure::resource("demo")
        .no_auth()
        .header("authorization", "Bearer identity")
        .build()
        .unwrap();
    for (model, header) in [
        (azure.responses("gpt-5-mini"), "api-key"),
        (azure.messages("claude"), "x-api-key"),
    ] {
        let request = crate::Request::prompt(model, "Hi");
        let headers = crate::client::compile_request_standalone(&request)
            .unwrap()
            .http_request
            .headers;
        assert_eq!(headers["authorization"], "Bearer identity");
        assert!(!headers.contains_key(header));
        let headers = crate::client::compile_request_standalone(&request.api_key("override"))
            .unwrap()
            .http_request
            .headers;
        assert_eq!(headers[header], "override");
        assert!(!headers.contains_key("authorization"));
    }
}
