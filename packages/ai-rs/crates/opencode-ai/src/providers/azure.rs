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
use crate::schema::options::{HttpOptions, NativeOptions, ToolUpdateKind};
use crate::schema::request::Request;
use crate::schema::tools::ToolEntry;
use crate::secret::Secret;
use crate::transport::ExecutedResponse;

define_provider_handle! {
    /// Typed Azure OpenAI & Azure AI Foundry provider handle serving Responses (default),
    /// Chat Completions, Foundry Anthropic Messages, images, decisions, and embeddings.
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

    /// Send no Azure key: the caller's `authorization` header, such as a Microsoft Entra ID token set with
    /// [`Self::header`], is the credential. A per-request `api_key` still replaces it.
    pub fn without_api_key(mut self) -> Self {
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

        let messages_base_url = match (base_url, resource_name) {
            (Some(u), _) => u.trim_end_matches('/').to_owned(),
            (None, Some(r)) => format!("https://{r}.services.ai.azure.com/anthropic/v1"),
            (None, None) => unreachable!("validated above"),
        };
        let messages_api = anthropic_messages::api().with(|o| {
            o.base_url = Some(messages_base_url);
            o.query = self.query_params.clone();
            o.auth = Some(messages_auth);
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

        pb.build().map(Azure::from_provider)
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
        request.set_header(header, raw);
        Ok(())
    })
}

fn missing_azure_key(message: impl Into<String>) -> AiError {
    AiError::new(AiErrorReason::Authentication, message.into())
        .with_code(Some("missing_azure_api_key".into()))
}

/// Azure OpenAI Responses: reuses [`OpenAiResponsesProtocol`] with Azure's v1-only WebSocket gate
/// (stripping `api-version`, omitting `openai-beta`, and sending stateless `store: false` steps in
/// full without `previous_response_id`) and endpoint-only compaction.
struct AzureResponsesProtocol;

// Azure's Responses WebSocket `previous_response_id` with `store: false` freezes the prompt cache
// prefix before the first reasoning item, re-writing subsequent history on every step. Sending full
// input over the reused WebSocket keeps persistent connection reuse while preserving prompt cache
// chaining.
fn azure_continuation(request: &Map<String, Value>) -> Option<Map<String, Value>> {
    if request.get("store") == Some(&Value::Bool(false)) {
        return None;
    }
    let mut fields = Map::with_capacity(request.len() + 1);
    fields.extend(
        request
            .iter()
            .filter(|(k, _)| k.as_str() != "input")
            .map(|(k, v)| (k.clone(), v.clone())),
    );
    Some(fields)
}

impl LanguageProtocol for AzureResponsesProtocol {
    fn id(&self) -> &'static str {
        OpenAiResponsesProtocol.id()
    }

    fn path(&self) -> &'static str {
        OpenAiResponsesProtocol.path()
    }

    fn supports_effort_updates(&self, request: &Request) -> bool {
        OpenAiResponsesProtocol.supports_effort_updates(request)
    }

    fn supports_async_tools(&self) -> bool {
        OpenAiResponsesProtocol.supports_async_tools()
    }

    fn tool_update_kinds(&self) -> &'static [ToolUpdateKind] {
        OpenAiResponsesProtocol.tool_update_kinds()
    }

    fn tool_update_declarable(&self, entry: &ToolEntry) -> bool {
        OpenAiResponsesProtocol.tool_update_declarable(entry)
    }

    fn tool_update_placeable(&self, request: &Request, index: usize) -> bool {
        OpenAiResponsesProtocol.tool_update_placeable(request, index)
    }

    fn websocket_support(&self) -> Option<WebSocketProtocolSupport> {
        let mut support = openai_responses::channel_support(
            "azure-openai-responses",
            "Azure OpenAI Responses",
            Some(WEBSOCKET_ROTATE_AFTER),
            Some(azure_continuation),
        );
        support.enabled = Some(Box::new(azure_websocket_enabled));
        support.url = Some(Box::new(strip_api_version));
        Some(support)
    }

    fn compaction(&self) -> Option<Arc<dyn CompactionProtocol>> {
        Some(Arc::new(OpenAiResponsesEndpointCompaction))
    }

    fn encode_request(&self, request: &Request) -> Result<Map<String, Value>> {
        OpenAiResponsesProtocol.encode_request(request)
    }

    fn decode_stream(&self, request: &Request, response: ExecutedResponse) -> EventStream {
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
    fn azure_websocket_skips_previous_response_id_when_store_is_false() {
        use serde_json::json;

        use crate::api::ApiImpl;
        use crate::transport::websocket::{ChannelMode, ChannelObservation};

        let model = Azure::resource("opencode-test")
            .api_key("azure-key")
            .build()
            .unwrap()
            .responses("deployment");
        let ApiImpl::Language(protocol) = &model.api().implementation else {
            panic!("expected language protocol");
        };
        let azure_ws = protocol.websocket_support().unwrap();
        assert!(azure_ws.headers.is_none());

        let step_body = |store: Option<bool>, second_prompt: Option<&str>| {
            let mut input = vec![json!({
                "type": "message",
                "role": "user",
                "content": [{ "type": "input_text", "text": "First" }]
            })];
            if let Some(prompt) = second_prompt {
                input.push(json!({
                    "type": "message",
                    "role": "user",
                    "content": [{ "type": "input_text", "text": prompt }]
                }));
            }
            let mut obj = Map::new();
            obj.insert("model".into(), json!("deployment"));
            if let Some(store) = store {
                obj.insert("store".into(), json!(store));
            }
            obj.insert("input".into(), Value::Array(input));
            obj
        };

        let make_checkpoint = |ws: &WebSocketProtocolSupport, store: Option<bool>| {
            let mut driver = (ws.make_driver)(step_body(store, None)).unwrap();
            let create = driver.create(None).unwrap();
            assert_eq!(create.mode, ChannelMode::Full);
            driver
                .observe(
                    &create,
                    r#"{"type":"response.created","response":{"id":"resp_a"}}"#,
                )
                .unwrap();
            match driver
                .observe(
                    &create,
                    r#"{"type":"response.completed","response":{"id":"resp_a"}}"#,
                )
                .unwrap()
            {
                ChannelObservation::Completed { checkpoint, .. } => checkpoint.unwrap(),
                other => panic!("expected Completed, got {other:?}"),
            }
        };

        // Azure with store: false sends full input without previous_response_id.
        let unstored_cp = make_checkpoint(&azure_ws, Some(false));
        let mut unstored_driver =
            (azure_ws.make_driver)(step_body(Some(false), Some("Second"))).unwrap();
        let unstored = unstored_driver.create(Some(&unstored_cp)).unwrap();
        assert_eq!(unstored.mode, ChannelMode::Full);
        let unstored_json: Value = serde_json::from_str(&unstored.message).unwrap();
        assert!(unstored_json.get("previous_response_id").is_none());
        assert_eq!(unstored_json["store"], json!(false));
        assert_eq!(unstored_json["input"].as_array().unwrap().len(), 2);

        // Azure with store: true continues incrementally with previous_response_id.
        let stored_cp = make_checkpoint(&azure_ws, Some(true));
        let mut stored_driver =
            (azure_ws.make_driver)(step_body(Some(true), Some("Second"))).unwrap();
        let stored = stored_driver.create(Some(&stored_cp)).unwrap();
        assert_eq!(stored.mode, ChannelMode::Incremental);
        let stored_json: Value = serde_json::from_str(&stored.message).unwrap();
        assert_eq!(stored_json["previous_response_id"], json!("resp_a"));
        assert_eq!(stored_json["store"], json!(true));
        assert_eq!(stored_json["input"].as_array().unwrap().len(), 1);

        // Azure with omitted store continues incrementally with previous_response_id.
        let omitted_cp = make_checkpoint(&azure_ws, None);
        let mut omitted_driver = (azure_ws.make_driver)(step_body(None, Some("Second"))).unwrap();
        let omitted = omitted_driver.create(Some(&omitted_cp)).unwrap();
        assert_eq!(omitted.mode, ChannelMode::Incremental);
        let omitted_json: Value = serde_json::from_str(&omitted.message).unwrap();
        assert_eq!(omitted_json["previous_response_id"], json!("resp_a"));
        assert!(omitted_json.get("store").is_none());
        assert_eq!(omitted_json["input"].as_array().unwrap().len(), 1);

        // OpenAiResponsesProtocol still continues statelessly when store: false.
        let openai_ws = OpenAiResponsesProtocol.websocket_support().unwrap();
        let openai_cp = make_checkpoint(&openai_ws, Some(false));
        let mut openai_driver =
            (openai_ws.make_driver)(step_body(Some(false), Some("Second"))).unwrap();
        let openai_next = openai_driver.create(Some(&openai_cp)).unwrap();
        assert_eq!(openai_next.mode, ChannelMode::Incremental);
        let openai_json: Value = serde_json::from_str(&openai_next.message).unwrap();
        assert_eq!(openai_json["previous_response_id"], json!("resp_a"));
    }
}
