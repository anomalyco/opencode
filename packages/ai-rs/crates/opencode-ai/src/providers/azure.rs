//! Azure OpenAI & Azure AI Foundry provider.
//!
//! Port of `packages/ai/src/providers/azure.ts` and `azure/{chat,responses,messages,images,decisions,embeddings}.ts`.

use std::collections::BTreeMap;
use std::sync::Arc;

use serde_json::{Map, Value};

use crate::api::{Api, CompactionProtocol, LanguageProtocol, WebSocketProtocolSupport};
use crate::error::{AiError, AiErrorReason, Result};
use crate::protocols::compaction::OpenAiResponsesEndpointCompaction;
use crate::protocols::openai_responses::{OpenAiResponsesProtocol, WEBSOCKET_ROTATE_AFTER};
use crate::protocols::shared::{openai_default_options, openai_responses_default_options};
use crate::protocols::{anthropic_messages, openai_chat, openai_responses};
use crate::provider::{AuthSource, Provider};
use crate::schema::events::EventStream;
use crate::schema::options::{HttpOptions, ToolUpdateKind};
use crate::schema::request::TextRequest;
use crate::schema::tools::ToolEntry;
use crate::secret::Secret;
use crate::transport::ExecutedResponse;

/// Typed Azure OpenAI & Azure AI Foundry provider handle serving Responses (default),
/// Chat Completions, Foundry Anthropic Messages, images, decisions, and embeddings.
#[derive(Clone)]
pub struct Azure {
    inner: Provider,
    routing: AzureRoutingConfig,
}

impl std::fmt::Debug for Azure {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Azure").field("inner", &self.inner).finish()
    }
}

impl Azure {
    /// Return ID.
    pub fn id(&self) -> &crate::schema::ids::ProviderId {
        self.inner.id()
    }

    /// All model IDs bundled in this provider's models.dev catalog (empty if none).
    pub fn models(&self) -> Vec<&str> {
        self.inner.models()
    }

    /// Return a modified copy with an explicit API key (keeping auth header/prefix).
    pub fn api_key(mut self, key: impl Into<Secret>) -> Self {
        self.inner = self.inner.api_key(key);
        self
    }

    /// Return a modified copy that sends no authentication header.
    pub fn no_auth(mut self) -> Self {
        self.inner = self.inner.no_auth();
        self
    }

    /// Return a modified copy replacing the authentication source.
    pub fn auth(mut self, auth: AuthSource) -> Self {
        self.inner = self.inner.auth(auth);
        self
    }

    /// Return a modified copy overriding `base_url`, re-deriving proxy, `/v1`, or deployment
    /// routing and `api-version` while preserving auth and default headers.
    pub fn base_url(mut self, base_url: impl Into<String>) -> Self {
        let raw = base_url.into();
        let trimmed = raw.trim();
        let effective = if !trimmed.is_empty() {
            Some(trimmed)
        } else if self.routing.resource_name.is_some() {
            None
        } else {
            Some("")
        };
        if let Ok((routing, messages_base_url)) = self.routing.resolve(effective) {
            for name in ["responses", "chat-completions"] {
                self.inner
                    .update_api_overrides(crate::api::ApiKind::Language, name, |o| {
                        routing.apply(o);
                    });
            }
            let messages_query = self.routing.query_params.clone();
            self.inner
                .update_api_overrides(crate::api::ApiKind::Language, "messages", |o| {
                    o.base_url_fn = None;
                    o.base_url = Some(messages_base_url);
                    o.query = messages_query;
                });
            #[cfg(feature = "image")]
            self.inner
                .update_api_overrides(crate::api::ApiKind::Image, "openai-images", |o| {
                    routing.apply(o);
                });
            #[cfg(feature = "decision")]
            self.inner.update_api_overrides(
                crate::api::ApiKind::Decision,
                "openai-decisions",
                |o| {
                    routing.apply(o);
                },
            );
            #[cfg(feature = "embedding")]
            self.inner.update_api_overrides(
                crate::api::ApiKind::Embedding,
                "openai-embeddings",
                |o| {
                    routing.apply(o);
                },
            );
        }
        self
    }

    /// Return a modified copy with an additional default request header.
    pub fn header(mut self, name: impl Into<String>, value: impl Into<String>) -> Self {
        self.inner = self.inner.header(name, value);
        self
    }

    /// Borrow the underlying dynamic [`Provider`].
    pub fn as_provider(&self) -> &Provider {
        &self.inner
    }

    /// Convert into the underlying dynamic [`Provider`].
    pub fn into_provider(self) -> Provider {
        self.inner
    }
}

impl AsRef<Provider> for Azure {
    fn as_ref(&self) -> &Provider {
        &self.inner
    }
}

impl From<Azure> for Provider {
    fn from(provider: Azure) -> Self {
        provider.inner
    }
}

#[derive(Clone)]
struct AzureRoutingConfig {
    resource_name: Option<String>,
    api_version: String,
    query_params: BTreeMap<String, String>,
    use_deployment_based_urls: bool,
}

impl AzureRoutingConfig {
    fn resolve(&self, base_url: Option<&str>) -> Result<(AzureRouting, String)> {
        let resource_name = self.resource_name.as_deref();
        let (root, messages_base_url) = match (base_url, resource_name) {
            (Some(u), _) => {
                let trimmed = u.trim_end_matches('/').to_owned();
                (trimmed.clone(), trimmed)
            }
            (None, Some(r)) => (
                format!("https://{r}.openai.azure.com/openai"),
                format!("https://{r}.services.ai.azure.com/anthropic/v1"),
            ),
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
        openai_query.insert("api-version".into(), self.api_version.clone());
        openai_query.extend(self.query_params.clone());

        let routing = if self.use_deployment_based_urls {
            AzureRouting::Deployments {
                root,
                query: openai_query,
            }
        } else if is_proxy {
            AzureRouting::Proxy {
                root,
                query: self.query_params.clone(),
            }
        } else {
            AzureRouting::StandardV1 {
                root,
                query: openai_query,
            }
        };
        Ok((routing, messages_base_url))
    }
}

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
                overrides.base_url = None;
                overrides.base_url_fn = Some(Arc::new(move |model_id| {
                    Ok(format!("{root_clone}/deployments/{model_id}"))
                }));
                overrides.query = query.clone();
            }
            Self::Proxy { root, query } => {
                overrides.base_url_fn = None;
                overrides.base_url = Some(root.clone());
                overrides.query = query.clone();
            }
            Self::StandardV1 { root, query } => {
                overrides.base_url_fn = None;
                overrides.base_url = Some(format!("{root}/v1"));
                overrides.query = query.clone();
            }
        }
    }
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
impl_provider_decision!(Azure);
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

    /// Send no Azure key: the caller's `authorization` header, such as a Microsoft Entra ID token set with
    /// [`Self::header`], is the credential. A per-request `api_key` still replaces it.
    pub fn no_auth(mut self) -> Self {
        self.api_key = AzureKey::None;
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

        let routing_config = AzureRoutingConfig {
            resource_name: resource_name.map(str::to_owned),
            api_version: self.api_version.unwrap_or_else(|| "v1".into()),
            query_params: self.query_params,
            use_deployment_based_urls: self.use_deployment_based_urls,
        };
        let (routing, messages_base_url) = routing_config.resolve(base_url)?;

        let openai_auth = azure_header_auth("api-key", self.api_key.clone());
        let messages_auth = azure_header_auth("x-api-key", self.api_key.clone());

        let responses_api =
            Api::language("responses", Arc::new(AzureResponsesProtocol)).with(|o| {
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

        let messages_api = anthropic_messages::api().with(|o| {
            o.base_url = Some(messages_base_url);
            o.query = routing_config.query_params.clone();
            o.auth = Some(messages_auth);
        });

        let mut pb = Provider::builder("azure")
            .http(self.http)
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

        #[cfg(feature = "decision")]
        {
            pb = pb.api(crate::protocols::openai_decisions::api().with(|o| {
                routing.apply(o);
                o.auth = Some(azure_header_auth("api-key", self.api_key.clone()));
            }));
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

        #[cfg(feature = "catalog")]
        {
            pb = pb.catalog(crate::catalog::azure());
        }

        pb.build().map(|inner| Azure {
            inner,
            routing: routing_config,
        })
    }
}

/// The key an Azure provider sends when a request carries none of its own.
#[derive(Clone, Default)]
enum AzureKey {
    /// Read `AZURE_OPENAI_API_KEY` on each request.
    #[default]
    Env,
    Explicit(Secret),
    /// Send no key, keeping the caller's `authorization` header.
    None,
}

/// Azure authentication: strips any stale `authorization` header and sets `api-key` (OpenAI)
/// or `x-api-key` (Anthropic on Foundry), honoring per-request `request.api_key` overrides.
fn azure_header_auth(header: &'static str, configured: AzureKey) -> AuthSource {
    AuthSource::custom(move |request, override_key| {
        let raw = match (override_key, &configured) {
            (Some(key), _) | (None, AzureKey::Explicit(key)) => {
                crate::provider::validate_explicit_key("azure", key)?.to_owned()
            }
            // Without a key, the caller's `authorization` header, such as a Microsoft Entra ID token, is the credential.
            (None, AzureKey::None) => return Ok(()),
            (None, AzureKey::Env) => std::env::var("AZURE_OPENAI_API_KEY")
                .ok()
                .filter(|v| !v.trim().is_empty())
                .ok_or_else(|| {
                    missing_azure_key(
                        "Missing API key for provider `azure` (checked: AZURE_OPENAI_API_KEY)",
                    )
                })?,
        };
        request.headers.remove("authorization");
        if !request.headers.contains_key(header) {
            request.set_header(header, raw);
        }
        Ok(())
    })
}

fn missing_azure_key(message: impl Into<String>) -> AiError {
    AiError::new(AiErrorReason::Authentication, message.into())
        .with_code(Some("missing_azure_api_key".into()))
}

/// Azure OpenAI Responses: reuses [`OpenAiResponsesProtocol`] with Azure's v1-only WebSocket gate
/// (stripping `api-version` and omitting `openai-beta`) and endpoint-only compaction.
struct AzureResponsesProtocol;

impl LanguageProtocol for AzureResponsesProtocol {
    fn id(&self) -> &'static str {
        OpenAiResponsesProtocol.id()
    }

    fn media_support(&self) -> Option<crate::MediaSupport> {
        OpenAiResponsesProtocol.media_support()
    }

    fn path(&self) -> &'static str {
        OpenAiResponsesProtocol.path()
    }

    fn supports_effort_updates(&self, request: &TextRequest) -> bool {
        OpenAiResponsesProtocol.supports_effort_updates(request)
    }

    fn supports_async_tools(&self) -> bool {
        OpenAiResponsesProtocol.supports_async_tools()
    }

    fn supports_namespaces(&self) -> bool {
        OpenAiResponsesProtocol.supports_namespaces()
    }

    fn tool_update_kinds(&self) -> &'static [ToolUpdateKind] {
        OpenAiResponsesProtocol.tool_update_kinds()
    }

    fn tool_update_declarable(&self, entry: &ToolEntry) -> bool {
        OpenAiResponsesProtocol.tool_update_declarable(entry)
    }

    fn tool_update_placeable(&self, request: &TextRequest, index: usize) -> bool {
        OpenAiResponsesProtocol.tool_update_placeable(request, index)
    }

    fn websocket_support(&self) -> Option<WebSocketProtocolSupport> {
        let mut support = openai_responses::channel_support(
            "azure-openai-responses",
            "Azure OpenAI Responses",
            Some(WEBSOCKET_ROTATE_AFTER),
        );
        support.enabled = Some(Box::new(azure_websocket_enabled));
        support.url = Some(Box::new(strip_api_version));
        Some(support)
    }

    fn compaction(&self) -> Option<Arc<dyn CompactionProtocol>> {
        Some(Arc::new(OpenAiResponsesEndpointCompaction))
    }

    fn encode_request(&self, request: &TextRequest) -> Result<Map<String, Value>> {
        OpenAiResponsesProtocol.encode_request(request)
    }

    fn decode_stream(&self, request: &TextRequest, response: ExecutedResponse) -> EventStream {
        OpenAiResponsesProtocol.decode_stream(request, response)
    }
}

fn azure_websocket_enabled(value: &str) -> bool {
    let Ok(url) = url::Url::parse(value) else {
        return false;
    };
    url.scheme() == "https"
        && url
            .host_str()
            .is_some_and(|host| host.ends_with(".openai.azure.com"))
        && url.path().ends_with("/openai/v1/responses")
        && url
            .query_pairs()
            .find(|(k, _)| k == "api-version")
            .is_some_and(|(_, v)| v == "v1")
}

fn strip_api_version(value: &str) -> String {
    let Ok(mut url) = url::Url::parse(value) else {
        return value.to_owned();
    };
    let kept: Vec<(String, String)> = url
        .query_pairs()
        .filter(|(k, _)| k != "api-version")
        .map(|(k, v)| (k.into_owned(), v.into_owned()))
        .collect();
    if kept.is_empty() {
        url.set_query(None);
    } else {
        url.query_pairs_mut().clear().extend_pairs(kept);
    }
    url.into()
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use super::*;

    #[test]
    fn azure_websocket_config_and_url_helpers() {
        let support = AzureResponsesProtocol.websocket_support().unwrap();
        assert_eq!(support.rotate_after, Some(Duration::from_secs(55 * 60)));
        assert!(support.headers.is_none());

        assert!(azure_websocket_enabled(
            "https://res.openai.azure.com/openai/v1/responses?api-version=v1"
        ));
        assert!(azure_websocket_enabled(
            "https://res.openai.azure.com/openai/v1/responses?api-version=v1&api-version=2025-04-01-preview"
        ));
        assert!(!azure_websocket_enabled(
            "https://res.openai.azure.com/openai/v1/responses?api-version=2025-04-01-preview&api-version=v1"
        ));
        assert!(!azure_websocket_enabled(
            "https://openai.azure.com/openai/v1/responses?api-version=v1"
        ));
        assert!(!azure_websocket_enabled("not a url"));

        assert_eq!(
            strip_api_version(
                "https://res.openai.azure.com/openai/v1/responses?api-version=v1&api-version=v2"
            ),
            "https://res.openai.azure.com/openai/v1/responses"
        );
        assert_eq!(
            strip_api_version(
                "https://res.openai.azure.com/openai/v1/responses?a=1&api-version=v1&b=2"
            ),
            "https://res.openai.azure.com/openai/v1/responses?a=1&b=2"
        );
    }

    #[test]
    fn post_build_base_url_rederives_routing_and_preserves_auth_and_headers() {
        let client = crate::Client::default();

        // Resource -> proxy drops `/v1` and `api-version`, preserving `.api_key()` and `.header()`.
        let proxied = Azure::resource("my-res")
            .api_version("2025-04-01-preview")
            .query_param("extra", "1")
            .build()
            .unwrap()
            .api_key("az-secret")
            .header("x-trace", "abc")
            .base_url("https://my-res.services.ai.azure.com/models/");
        let resp_req = client
            .compile_request(&TextRequest::prompt(proxied.responses("gpt-5.4"), "hi"))
            .unwrap();
        assert_eq!(
            resp_req.http_request.url,
            "https://my-res.services.ai.azure.com/models/responses?extra=1"
        );
        assert_eq!(
            resp_req
                .http_request
                .headers
                .get("api-key")
                .map(String::as_str),
            Some("az-secret")
        );
        assert_eq!(
            resp_req
                .http_request
                .headers
                .get("x-trace")
                .map(String::as_str),
            Some("abc")
        );
        assert_eq!(
            proxied.messages("claude-sonnet-4-6").base_url(),
            Some("https://my-res.services.ai.azure.com/models")
        );

        // Proxy -> `.openai.azure.com` restores `/v1` and `api-version`, preserving `.no_auth()`.
        let restored = Azure::from_base_url("https://proxy.test/models")
            .api_key("az-secret")
            .api_version("2025-04-01-preview")
            .build()
            .unwrap()
            .no_auth()
            .header("authorization", "Bearer entra")
            .base_url("https://other.openai.azure.com/openai/");
        let restored_req = client
            .compile_request(&TextRequest::prompt(restored.chat("gpt-5.4"), "hi"))
            .unwrap();
        assert_eq!(
            restored_req.http_request.url,
            "https://other.openai.azure.com/openai/v1/chat/completions?api-version=2025-04-01-preview"
        );
        assert!(!restored_req.http_request.headers.contains_key("api-key"));
        assert_eq!(
            restored_req
                .http_request
                .headers
                .get("authorization")
                .map(String::as_str),
            Some("Bearer entra")
        );

        // Deployment-based URLs re-derive `/deployments/<model>` and keep `api-version`.
        let deployed = Azure::resource("my-res")
            .use_deployment_based_urls(true)
            .api_key("az-secret")
            .build()
            .unwrap()
            .base_url("https://other.openai.azure.com/openai");
        let dep_req = client
            .compile_request(&TextRequest::prompt(deployed.chat("my-dep"), "hi"))
            .unwrap();
        assert_eq!(
            dep_req.http_request.url,
            "https://other.openai.azure.com/openai/deployments/my-dep/chat/completions?api-version=v1"
        );

        // `Debug` does not leak configured query parameters or API keys.
        let dbg = format!("{proxied:?}");
        assert!(!dbg.contains("az-secret"));
    }
}
