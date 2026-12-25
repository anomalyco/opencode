//! Google Vertex AI provider ([`GoogleVertex`]).
//!
//! Port of `packages/ai/src/providers/google-vertex.ts` supporting all six Vertex language APIs:
//! - `"generate-content"` (default): Gemini on Vertex (publisher models, tuned `endpoints/{id}`,
//!   billing `labels`, `x-vertex-ai-llm-shared-request-type` service tier header, Express Mode
//!   API keys or OAuth/ADC)
//! - `"interactions"`: Google Interactions on Vertex (`?alt=sse`, service tier header, Express
//!   Mode or OAuth/ADC)
//! - `"chat-completions"`: Vertex OpenAPI Chat Completions for MaaS models (OAuth/ADC only)
//! - `"responses"`: Vertex OpenAPI Responses for Grok models (`store: false`, OAuth/ADC only)
//! - `"messages"`: Anthropic Claude on Vertex (`:streamRawPredict`, `anthropic_version:
//!   "vertex-2023-10-16"`, OAuth/ADC only)
//! - `"mistral-chat"`: Mistral on Vertex (`:streamRawPredict`, omits `prompt_cache_key`,
//!   OAuth/ADC only)

use std::borrow::Cow;
use std::collections::BTreeMap;
use std::sync::Arc;

use serde_json::{Map, Value};

use crate::api::{Api, BaseUrlFn, CompiledRequest, LanguageProtocol};
use crate::auth::google_adc::GoogleAdcAuth;
use crate::client::RunOptions;
use crate::error::{AiError, AiErrorReason, Result};
use crate::protocols::{
    anthropic_messages, gemini, google_interactions, mistral_chat, open_responses, openai_chat,
};
use crate::provider::{AuthResolver, AuthSource, Model, ModelDefinition, Provider};
use crate::schema::events::EventStream;
use crate::schema::options::{
    ExplicitCacheCapability, HttpOptions, NativeOptions, TimeoutConfig, ToolSchemaSanitizer,
    ToolUpdateKind,
};
use crate::schema::request::Request;
use crate::schema::tools::ToolEntry;
use crate::secret::Secret;
use crate::transport::{BoxFuture, ExecutedResponse, RequestExecutor};

pub(crate) const PROVIDER_ID: &str = "google-vertex";
pub(crate) const METADATA_KEY: &str = "vertex";
pub(crate) const EXPRESS_BASE_URL: &str = "https://aiplatform.googleapis.com/v1/publishers/google";

pub use crate::protocols::gemini::{GeminiOptions, GeminiThinkingConfig, SafetySetting};
#[cfg(feature = "image")]
pub use crate::protocols::google_images::GoogleImageOptions;
pub use crate::protocols::google_interactions::GoogleInteractionsOptions;
#[cfg(feature = "image")]
pub use crate::protocols::google_interactions_images::{
    GoogleInteractionsImageAnnotation, GoogleInteractionsImageOptions,
    GoogleInteractionsImageResponseFormat,
};
#[cfg(feature = "speech")]
pub use crate::protocols::google_speech::GoogleSpeechOptions;
#[cfg(feature = "transcription")]
pub use crate::protocols::google_transcription::GoogleTranscriptionOptions;
#[cfg(feature = "embedding")]
pub use crate::protocols::google_vertex_embed_content::GoogleVertexEmbeddingOptions;
#[cfg(feature = "embedding")]
pub use crate::protocols::google_vertex_predict_embeddings::GoogleVertexPredictEmbeddingOptions;
const VERTEX_ANTHROPIC_VERSION: &str = "vertex-2023-10-16";

/// Compute the Vertex AI API hostname for `location`.
pub(crate) fn vertex_host(location: &str) -> String {
    if location == "global" {
        return "aiplatform.googleapis.com".to_owned();
    }
    if location == "eu" || location == "us" {
        return format!("aiplatform.{location}.rep.googleapis.com");
    }
    format!("{location}-aiplatform.googleapis.com")
}

fn is_tuned_model(model_id: &str) -> bool {
    model_id.starts_with("endpoints/")
}

fn config_error(message: impl Into<String>) -> AiError {
    AiError::new(
        AiErrorReason::ProviderConfiguration {
            provider: PROVIDER_ID.into(),
        },
        message.into(),
    )
}

fn service_tier_header(request: &Request) -> BTreeMap<String, String> {
    let mut headers = BTreeMap::new();
    if let Some(tier) = request.native.get("serviceTier").and_then(Value::as_str) {
        headers.insert(
            "x-vertex-ai-llm-shared-request-type".to_owned(),
            tier.to_owned(),
        );
    }
    headers
}

define_provider_handle! {
    /// Typed Google Vertex AI provider handle serving Gemini GenerateContent, Interactions,
    /// OpenAI Chat/Responses, Anthropic Messages, Mistral, images, decisions, embeddings, speech, and
    /// transcription.
    ///
    /// Model constructors return `Result<Model>` because Vertex resolves regional/project/Express
    /// endpoints per model ID and validates configuration (e.g. missing project or tuned model
    /// under Express Mode) without panicking.
    pub struct GoogleVertex;
}
impl_provider_default_from_env!(GoogleVertex);

impl GoogleVertex {
    /// Build a Google Vertex AI provider using ambient GCP environment settings
    /// (`GOOGLE_VERTEX_PROJECT`, `GOOGLE_VERTEX_LOCATION`, `GOOGLE_VERTEX_API_KEY`, or ADC).
    pub fn from_env() -> Self {
        Self::builder().build()
    }

    /// Start configuring a Google Vertex AI provider (`project`, `location`, `api_key`, `access_token`, ...).
    pub fn builder() -> GoogleVertexBuilder {
        GoogleVertexBuilder::default()
    }

    /// Build a default (`generate-content`) Vertex language [`Model`].
    pub fn model(&self, model_id: impl Into<crate::schema::ids::ModelId>) -> Result<Model> {
        self.inner.try_model(model_id)
    }

    /// Build a Vertex language [`Model`] with explicit API selection and/or overrides.
    pub fn model_with(
        &self,
        model_id: impl Into<crate::schema::ids::ModelId>,
        definition: ModelDefinition,
    ) -> Result<Model> {
        self.inner.try_model_with(model_id, definition)
    }

    /// Build a Vertex Gemini GenerateContent [`Model`].
    pub fn gemini(&self, model_id: impl Into<crate::schema::ids::ModelId>) -> Result<Model> {
        self.inner
            .try_model_with(model_id, ModelDefinition::api("generate-content"))
    }

    /// Build a Vertex Google Interactions [`Model`].
    pub fn interactions(&self, model_id: impl Into<crate::schema::ids::ModelId>) -> Result<Model> {
        self.inner
            .try_model_with(model_id, ModelDefinition::api("interactions"))
    }

    /// Build a Vertex OpenAI-compatible Chat Completions [`Model`].
    pub fn chat(&self, model_id: impl Into<crate::schema::ids::ModelId>) -> Result<Model> {
        self.inner
            .try_model_with(model_id, ModelDefinition::api("chat-completions"))
    }

    /// Build a Vertex Open Responses [`Model`].
    pub fn responses(&self, model_id: impl Into<crate::schema::ids::ModelId>) -> Result<Model> {
        self.inner
            .try_model_with(model_id, ModelDefinition::api("responses"))
    }

    /// Build a Vertex Anthropic Messages (Claude on Vertex) [`Model`].
    pub fn messages(&self, model_id: impl Into<crate::schema::ids::ModelId>) -> Result<Model> {
        self.inner
            .try_model_with(model_id, ModelDefinition::api("messages"))
    }

    /// Build a Vertex Mistral [`Model`].
    pub fn mistral(&self, model_id: impl Into<crate::schema::ids::ModelId>) -> Result<Model> {
        self.inner
            .try_model_with(model_id, ModelDefinition::api("mistral-chat"))
    }

    /// Build a Vertex decision [`Model`].
    #[cfg(feature = "decision")]
    pub fn decision(&self, model_id: impl Into<crate::schema::ids::ModelId>) -> Result<Model> {
        self.inner.try_decision(model_id)
    }

    /// Build a Vertex decision [`Model`] with explicit overrides.
    #[cfg(feature = "decision")]
    pub fn decision_with(
        &self,
        model_id: impl Into<crate::schema::ids::ModelId>,
        definition: ModelDefinition,
    ) -> Result<Model> {
        self.inner.try_decision_with(model_id, definition)
    }

    /// Build a Vertex default image [`Model`].
    #[cfg(feature = "image")]
    pub fn image(&self, model_id: impl Into<crate::schema::ids::ModelId>) -> Result<Model> {
        self.inner.try_image(model_id)
    }

    /// Build a Vertex Google Interactions image [`Model`].
    #[cfg(feature = "image")]
    pub fn interactions_image(
        &self,
        model_id: impl Into<crate::schema::ids::ModelId>,
    ) -> Result<Model> {
        self.inner
            .try_image_with(model_id, ModelDefinition::api("interactions-images"))
    }

    /// Build a Vertex image [`Model`] with explicit API selection and/or overrides.
    #[cfg(feature = "image")]
    pub fn image_with(
        &self,
        model_id: impl Into<crate::schema::ids::ModelId>,
        definition: ModelDefinition,
    ) -> Result<Model> {
        self.inner.try_image_with(model_id, definition)
    }

    /// Build a Vertex embedding [`Model`]: selects `google-vertex-embed-content` for
    /// `gemini-embedding-2*` and `google-vertex-predict-embeddings` for all other models.
    #[cfg(feature = "embedding")]
    pub fn embedding(&self, model_id: impl Into<crate::schema::ids::ModelId>) -> Result<Model> {
        let id = model_id.into();
        let api_name = if id.as_str().starts_with("gemini-embedding-2") {
            "google-vertex-embed-content"
        } else {
            "google-vertex-predict-embeddings"
        };
        self.inner
            .try_embedding_with(id, ModelDefinition::api(api_name))
    }

    /// Build a Vertex embedding [`Model`] with explicit API selection and/or overrides.
    #[cfg(feature = "embedding")]
    pub fn embedding_with(
        &self,
        model_id: impl Into<crate::schema::ids::ModelId>,
        definition: ModelDefinition,
    ) -> Result<Model> {
        self.inner.try_embedding_with(model_id, definition)
    }

    /// Build a Vertex speech [`Model`].
    #[cfg(feature = "speech")]
    pub fn speech(&self, model_id: impl Into<crate::schema::ids::ModelId>) -> Result<Model> {
        self.inner.try_speech(model_id)
    }

    /// Build a Vertex speech [`Model`] with explicit overrides.
    #[cfg(feature = "speech")]
    pub fn speech_with(
        &self,
        model_id: impl Into<crate::schema::ids::ModelId>,
        definition: ModelDefinition,
    ) -> Result<Model> {
        self.inner.try_speech_with(model_id, definition)
    }

    /// Build a Vertex transcription [`Model`].
    #[cfg(feature = "transcription")]
    pub fn transcription(&self, model_id: impl Into<crate::schema::ids::ModelId>) -> Result<Model> {
        self.inner.try_transcription(model_id)
    }

    /// Build a Vertex transcription [`Model`] with explicit overrides.
    #[cfg(feature = "transcription")]
    pub fn transcription_with(
        &self,
        model_id: impl Into<crate::schema::ids::ModelId>,
        definition: ModelDefinition,
    ) -> Result<Model> {
        self.inner.try_transcription_with(model_id, definition)
    }
}

/// Hand-written builder for the Google Vertex AI [`GoogleVertex`] provider.
#[derive(Clone, Default)]
pub struct GoogleVertexBuilder {
    project: Option<String>,
    location: Option<String>,
    base_url: Option<String>,
    access_token: Option<Secret>,
    api_key: Option<Secret>,
    custom_auth: Option<AuthSource>,
    headers: BTreeMap<String, String>,
    http: HttpOptions,
    native_defaults: NativeOptions,
}

impl GoogleVertexBuilder {
    /// Set project.
    pub fn project(mut self, project: impl Into<String>) -> Self {
        self.project = Some(project.into());
        self
    }

    /// Set location.
    pub fn location(mut self, location: impl Into<String>) -> Self {
        self.location = Some(location.into());
        self
    }

    /// Set base URL.
    pub fn base_url(mut self, base_url: impl Into<String>) -> Self {
        self.base_url = Some(base_url.into());
        self
    }

    /// Set access token.
    pub fn access_token(mut self, token: impl Into<Secret>) -> Self {
        self.access_token = Some(token.into());
        self
    }

    /// Set API key.
    pub fn api_key(mut self, key: impl Into<Secret>) -> Self {
        let secret = key.into();
        if !secret.expose().is_empty() {
            self.api_key = Some(secret);
        }
        self
    }

    /// Set auth.
    pub fn auth(mut self, auth: AuthSource) -> Self {
        self.custom_auth = Some(auth);
        self
    }

    /// Set labels.
    pub fn labels(
        mut self,
        labels: impl IntoIterator<Item = (impl Into<String>, impl Into<String>)>,
    ) -> Self {
        let mut map = Map::new();
        for (k, v) in labels {
            map.insert(k.into(), Value::String(v.into()));
        }
        self.native_defaults
            .insert("labels".into(), Value::Object(map));
        self
    }

    /// Set service tier.
    pub fn service_tier(mut self, tier: impl Into<String>) -> Self {
        self.native_defaults
            .insert("serviceTier".into(), Value::String(tier.into()));
        self
    }

    /// Set header.
    pub fn header(mut self, name: impl Into<String>, value: impl Into<String>) -> Self {
        self.headers
            .insert(name.into().to_ascii_lowercase(), value.into());
        self
    }

    /// Set HTTP.
    pub fn http(mut self, http: HttpOptions) -> Self {
        self.http = self.http.merge(&http);
        self
    }

    /// Build a Vertex [`GoogleVertex`] provider serving all 6 language APIs.
    pub fn build(self) -> GoogleVertex {
        let read_env = |name: &str| std::env::var(name).ok();

        let invalid: Option<&'static str> = if self.api_key.is_some()
            && (self.access_token.is_some() || self.custom_auth.is_some())
        {
            Some("Google Vertex apiKey cannot be combined with accessToken or auth")
        } else {
            None
        };

        let explicit_project_or_location = self.project.is_some() || self.location.is_some();
        let location = self.location.clone().unwrap_or_else(|| {
            [
                "GOOGLE_VERTEX_LOCATION",
                "GOOGLE_CLOUD_LOCATION",
                "VERTEX_LOCATION",
            ]
            .iter()
            .find_map(|name| read_env(name))
            .unwrap_or_else(|| "global".to_owned())
        });
        let project = self.project.clone().or_else(|| {
            [
                "GOOGLE_VERTEX_PROJECT",
                "GOOGLE_CLOUD_PROJECT",
                "GCP_PROJECT",
                "GCLOUD_PROJECT",
            ]
            .iter()
            .find_map(|name| read_env(name))
        });

        // Same precedence as Google's Gen AI SDK: an explicit project or location selects Google
        // credentials, so an ambient GOOGLE_VERTEX_API_KEY cannot replace them.
        let express_key: Option<Secret> =
            if self.access_token.is_some() || self.custom_auth.is_some() {
                None
            } else if let Some(k) = &self.api_key {
                Some(k.clone())
            } else if explicit_project_or_location {
                None
            } else {
                read_env("GOOGLE_VERTEX_API_KEY").map(Secret::new)
            };

        let oauth_auth = if let Some(custom) = self.custom_auth.clone() {
            custom
        } else if let Some(token) = &self.access_token {
            AuthSource::bearer(token.clone())
        } else {
            AuthSource::async_resolver(Arc::new(GoogleAdcAuth::new()))
        };

        let express_or_oauth_auth = AuthSource::async_resolver(Arc::new(VertexHybridAuth {
            express_key: express_key.clone(),
            oauth: oauth_auth.clone(),
        }));

        let base_url_opt = self.base_url.clone();
        let publisher_url: BaseUrlFn = {
            let location = location.clone();
            let project = project.clone();
            let express_key = express_key.clone();
            let base_url_opt = base_url_opt.clone();
            Arc::new(move |model_id: &str| {
                if let Some(msg) = invalid {
                    return Err(config_error(msg));
                }
                if express_key.is_some() && is_tuned_model(model_id) {
                    return Err(config_error(
                        "Google Vertex tuned models do not support Express Mode API keys",
                    ));
                }
                if let Some(custom) = &base_url_opt {
                    return Ok(custom.clone());
                }
                if let Some(key) = &express_key
                    && !key.expose().is_empty()
                {
                    return Ok(EXPRESS_BASE_URL.to_owned());
                }
                let proj = project
                    .as_deref()
                    .filter(|p| !p.is_empty())
                    .ok_or_else(|| {
                        config_error(
                            "Google Vertex requires a project when baseURL is not configured",
                        )
                    })?;
                let suffix = if is_tuned_model(model_id) {
                    ""
                } else {
                    "/publishers/google"
                };
                Ok(format!(
                    "https://{}/v1beta1/projects/{proj}/locations/{location}{suffix}",
                    vertex_host(&location)
                ))
            })
        };

        let interactions_url: BaseUrlFn = {
            let location = location.clone();
            let project = project.clone();
            let express_key = express_key.clone();
            let base_url_opt = base_url_opt.clone();
            Arc::new(move |_model_id: &str| {
                if let Some(msg) = invalid {
                    return Err(config_error(msg));
                }
                if let Some(custom) = &base_url_opt {
                    return Ok(custom.clone());
                }
                if express_key.is_some() {
                    return Ok(format!(
                        "https://{}/v1beta1/locations/{location}",
                        vertex_host(&location)
                    ));
                }
                let proj = project
                    .as_deref()
                    .filter(|p| !p.is_empty())
                    .ok_or_else(|| {
                        config_error(
                            "Google Vertex requires a project when baseURL is not configured",
                        )
                    })?;
                Ok(format!(
                    "https://{}/v1beta1/projects/{proj}/locations/{location}",
                    vertex_host(&location)
                ))
            })
        };

        let make_oauth_url =
            |label: &'static str, fmt_url: fn(&str, &str) -> String| -> BaseUrlFn {
                let has_api_key = self.api_key.is_some();
                let base_url_opt = base_url_opt.clone();
                let project = project.clone();
                let location = location.clone();
                Arc::new(move |_model_id: &str| {
                    if let Some(msg) = invalid {
                        return Err(config_error(msg));
                    }
                    if has_api_key {
                        return Err(config_error(format!(
                            "Google Vertex {label} does not support API keys"
                        )));
                    }
                    if let Some(custom) = &base_url_opt {
                        return Ok(custom.clone());
                    }
                    let proj = project
                        .as_deref()
                        .filter(|p| !p.is_empty())
                        .ok_or_else(|| {
                            config_error(
                                "Google Vertex requires a project when baseURL is not configured",
                            )
                        })?;
                    Ok(fmt_url(proj, &location))
                })
            };

        let openapi_url = |proj: &str, loc: &str| {
            format!(
                "https://aiplatform.googleapis.com/v1/projects/{proj}/locations/{loc}/endpoints/openapi"
            )
        };
        let anthropic_url = |proj: &str, loc: &str| {
            format!(
                "https://{}/v1/projects/{proj}/locations/{loc}/publishers/anthropic/models",
                vertex_host(loc)
            )
        };
        let mistral_url = |proj: &str, loc: &str| {
            format!(
                "https://{}/v1/projects/{proj}/locations/{loc}/publishers/mistralai/models",
                vertex_host(loc)
            )
        };

        let gemini_api =
            Api::language("generate-content", Arc::new(VertexGeminiProtocol)).with(|o| {
                o.base_url_fn = Some(publisher_url.clone());
                o.auth = Some(express_or_oauth_auth.clone());
            });

        let interactions_api = Api::language("interactions", Arc::new(VertexInteractionsProtocol))
            .with(|o| {
                o.base_url_fn = Some(interactions_url.clone());
                o.auth = Some(express_or_oauth_auth.clone());
                o.query.insert("alt".into(), "sse".into());
            });

        let chat_api = openai_chat::api().with(|o| {
            o.base_url_fn = Some(make_oauth_url("Chat", openapi_url));
            o.auth = Some(oauth_auth.clone());
        });

        let responses_api = open_responses::api().with(|o| {
            o.base_url_fn = Some(make_oauth_url("Responses", openapi_url));
            o.auth = Some(oauth_auth.clone());
            o.native_defaults = open_responses::stateless_responses();
        });

        let messages_api = Api::language("messages", Arc::new(VertexMessagesProtocol)).with(|o| {
            o.base_url_fn = Some(make_oauth_url("Messages", anthropic_url));
            o.auth = Some(oauth_auth.clone());
            o.capabilities.explicit_cache = Some(ExplicitCacheCapability::All);
        });

        let mistral_api =
            Api::language("mistral-chat", Arc::new(VertexMistralProtocol)).with(|o| {
                o.base_url_fn = Some(make_oauth_url("Mistral", mistral_url));
                o.auth = Some(oauth_auth);
            });

        let mut builder = Provider::builder(PROVIDER_ID)
            .metadata_key(METADATA_KEY)
            .api(gemini_api)
            .api(interactions_api)
            .api(chat_api)
            .api(responses_api)
            .api(messages_api)
            .api(mistral_api)
            .http(self.http)
            .native_defaults(self.native_defaults);

        #[cfg(feature = "image")]
        {
            let google_img_api = crate::protocols::google_images::api().with(|o| {
                o.base_url_fn = Some(publisher_url.clone());
                o.auth = Some(express_or_oauth_auth.clone());
            });
            let interactions_img_api =
                crate::protocols::google_interactions_images::api().with(|o| {
                    o.base_url_fn = Some(interactions_url.clone());
                    o.auth = Some(express_or_oauth_auth.clone());
                });
            builder = builder.api(google_img_api).api(interactions_img_api);
        }
        #[cfg(feature = "decision")]
        {
            builder = builder.api(crate::protocols::google_decisions::api().with(|o| {
                o.base_url_fn = Some(interactions_url);
                o.auth = Some(express_or_oauth_auth.clone());
            }));
        }
        #[cfg(feature = "embedding")]
        {
            let is_express = express_key.is_some();
            let has_explicit_base = base_url_opt.is_some();
            let publisher_for_embed = publisher_url.clone();
            let embed_content_url: BaseUrlFn = Arc::new(move |model_id: &str| {
                if let Some(msg) = invalid {
                    return Err(config_error(msg));
                }
                if is_express && !has_explicit_base && !is_tuned_model(model_id) {
                    return Err(config_error(
                        "Google Vertex embedContent does not support Express Mode API keys; use project credentials",
                    ));
                }
                publisher_for_embed(model_id)
            });
            let predict_api = crate::protocols::google_vertex_predict_embeddings::api().with(|o| {
                o.base_url_fn = Some(publisher_url.clone());
                o.auth = Some(express_or_oauth_auth.clone());
                o.max_values = Some(Arc::new(|model_id| {
                    Some(if model_id.starts_with("gemini-embedding-001") {
                        1
                    } else {
                        crate::protocols::google_vertex_predict_embeddings::MAX_INSTANCES
                    })
                }));
            });
            let embed_content_api =
                crate::protocols::google_vertex_embed_content::api().with(|o| {
                    o.base_url_fn = Some(embed_content_url);
                    o.auth = Some(express_or_oauth_auth.clone());
                });
            builder = builder.api(predict_api).api(embed_content_api);
        }
        #[cfg(feature = "speech")]
        {
            let speech_api = crate::protocols::google_speech::api().with(|o| {
                o.base_url_fn = Some(publisher_url.clone());
                o.auth = Some(express_or_oauth_auth.clone());
            });
            builder = builder.api(speech_api);
        }
        #[cfg(feature = "transcription")]
        {
            let tx_api = crate::protocols::google_transcription::api().with(|o| {
                o.base_url_fn = Some(publisher_url);
                o.auth = Some(express_or_oauth_auth);
            });
            builder = builder.api(tx_api);
        }

        for (k, v) in self.headers {
            builder = builder.header(k, v);
        }

        GoogleVertex::from_provider(builder.build_builtin())
    }
}

/// Auth resolver for Express-capable Vertex APIs (`generate-content`, `interactions`):
/// per-request `api_key` overrides ALWAYS send `x-goog-api-key` (never `authorization`).
struct VertexHybridAuth {
    express_key: Option<Secret>,
    oauth: AuthSource,
}

impl AuthResolver for VertexHybridAuth {
    fn resolve<'a>(
        &'a self,
        provider: &'a str,
        override_key: Option<&'a Secret>,
    ) -> BoxFuture<'a, Result<Vec<(String, String)>>> {
        Box::pin(async move {
            if let Some(key) = override_key {
                let raw = crate::provider::validate_explicit_key(provider, key)?;
                return Ok(vec![("x-goog-api-key".into(), raw.to_owned())]);
            }
            if let Some(key) = &self.express_key {
                let raw = crate::provider::validate_explicit_key(provider, key)?;
                return Ok(vec![("x-goog-api-key".into(), raw.to_owned())]);
            }
            self.oauth.resolve_async(provider, None).await
        })
    }

    fn resolve_sync(
        &self,
        provider: &str,
        override_key: Option<&Secret>,
    ) -> Result<Vec<(String, String)>> {
        if let Some(key) = override_key {
            let raw = crate::provider::validate_explicit_key(provider, key)?;
            return Ok(vec![("x-goog-api-key".into(), raw.to_owned())]);
        }
        if let Some(key) = &self.express_key {
            let raw = crate::provider::validate_explicit_key(provider, key)?;
            return Ok(vec![("x-goog-api-key".into(), raw.to_owned())]);
        }
        Ok(self.oauth.resolve(provider, None)?.into_iter().collect())
    }
}

// =============================================================================
// 1. Vertex Gemini Protocol Wrapper
// =============================================================================

struct VertexGeminiProtocol;

impl LanguageProtocol for VertexGeminiProtocol {
    fn id(&self) -> &'static str {
        gemini::ADAPTER
    }

    fn path(&self) -> &'static str {
        "/models/{model}:streamGenerateContent?alt=sse"
    }

    fn path_for(&self, request: &Request) -> Cow<'static, str> {
        let model = request.model.id();
        if is_tuned_model(model) {
            Cow::Owned(format!("/{model}:streamGenerateContent?alt=sse"))
        } else {
            Cow::Owned(format!("/models/{model}:streamGenerateContent?alt=sse"))
        }
    }

    fn extra_headers(
        &self,
        request: &Request,
        _body: &Map<String, Value>,
        _existing_headers: &BTreeMap<String, String>,
    ) -> BTreeMap<String, String> {
        service_tier_header(request)
    }

    fn sanitizer(&self) -> Option<ToolSchemaSanitizer> {
        Some(ToolSchemaSanitizer::Gemini)
    }

    fn encode_request(&self, request: &Request) -> Result<Map<String, Value>> {
        let mut body = gemini::encode_gemini_body(request)?;
        // Vertex maps `serviceTier` to `x-vertex-ai-llm-shared-request-type` header instead of body.
        body.remove("serviceTier");
        if let Some(labels_obj) = request.native.get("labels").and_then(Value::as_object) {
            let filtered: Map<String, Value> = labels_obj
                .iter()
                .filter_map(|(k, v)| v.as_str().map(|s| (k.clone(), Value::String(s.to_owned()))))
                .collect();
            body.insert("labels".into(), Value::Object(filtered));
        }
        Ok(body)
    }

    fn decode_stream(&self, request: &Request, response: ExecutedResponse) -> EventStream {
        gemini::GeminiProtocol.decode_stream(request, response)
    }

    fn execute_stream<'a>(
        &'a self,
        request: &'a Request,
        compiled: CompiledRequest,
        executor: &'a RequestExecutor,
        timeouts: TimeoutConfig,
        options: &'a RunOptions,
    ) -> BoxFuture<'a, Result<EventStream>> {
        gemini::execute_gemini_stream(
            request.clone(),
            compiled,
            executor.clone(),
            timeouts,
            options.middlewares.clone(),
        )
    }
}

// =============================================================================
// 2. Vertex Interactions Protocol Wrapper
// =============================================================================

struct VertexInteractionsProtocol;

impl LanguageProtocol for VertexInteractionsProtocol {
    fn id(&self) -> &'static str {
        google_interactions::ADAPTER
    }

    fn path(&self) -> &'static str {
        "/interactions"
    }

    fn extra_headers(
        &self,
        request: &Request,
        _body: &Map<String, Value>,
        _existing_headers: &BTreeMap<String, String>,
    ) -> BTreeMap<String, String> {
        service_tier_header(request)
    }

    fn sanitizer(&self) -> Option<ToolSchemaSanitizer> {
        Some(ToolSchemaSanitizer::Gemini)
    }

    fn tool_update_kinds(&self) -> &'static [ToolUpdateKind] {
        google_interactions::GoogleInteractionsProtocol.tool_update_kinds()
    }

    fn tool_update_placeable(&self, request: &Request, index: usize) -> bool {
        google_interactions::GoogleInteractionsProtocol.tool_update_placeable(request, index)
    }

    fn tool_update_declarable(&self, tool: &ToolEntry) -> bool {
        google_interactions::GoogleInteractionsProtocol.tool_update_declarable(tool)
    }

    fn encode_request(&self, request: &Request) -> Result<Map<String, Value>> {
        google_interactions::encode_interactions_body(request)
    }

    fn decode_stream(&self, request: &Request, response: ExecutedResponse) -> EventStream {
        google_interactions::GoogleInteractionsProtocol.decode_stream(request, response)
    }

    fn execute_stream<'a>(
        &'a self,
        request: &'a Request,
        compiled: CompiledRequest,
        executor: &'a RequestExecutor,
        timeouts: TimeoutConfig,
        options: &'a RunOptions,
    ) -> BoxFuture<'a, Result<EventStream>> {
        google_interactions::execute_interactions_stream(
            request.clone(),
            compiled,
            executor.clone(),
            timeouts,
            options.middlewares.clone(),
        )
    }
}

// =============================================================================
// 3. Vertex Anthropic Messages Protocol (`:streamRawPredict`)
// =============================================================================

struct VertexMessagesProtocol;

impl LanguageProtocol for VertexMessagesProtocol {
    fn id(&self) -> &'static str {
        anthropic_messages::AnthropicMessagesProtocol.id()
    }

    fn path(&self) -> &'static str {
        "/{model}:streamRawPredict"
    }

    fn path_for(&self, request: &Request) -> Cow<'static, str> {
        Cow::Owned(format!("/{}:streamRawPredict", request.model.id()))
    }

    fn fixed_headers(&self) -> &'static [(&'static str, &'static str)] {
        anthropic_messages::AnthropicMessagesProtocol.fixed_headers()
    }

    fn extra_headers(
        &self,
        request: &Request,
        body: &Map<String, Value>,
        existing_headers: &BTreeMap<String, String>,
    ) -> BTreeMap<String, String> {
        anthropic_messages::AnthropicMessagesProtocol.extra_headers(request, body, existing_headers)
    }

    fn supports_effort_updates(&self, request: &Request) -> bool {
        anthropic_messages::AnthropicMessagesProtocol.supports_effort_updates(request)
    }

    fn tool_update_kinds(&self) -> &'static [ToolUpdateKind] {
        anthropic_messages::AnthropicMessagesProtocol.tool_update_kinds()
    }

    fn tool_update_placeable(&self, request: &Request, index: usize) -> bool {
        anthropic_messages::AnthropicMessagesProtocol.tool_update_placeable(request, index)
    }

    fn encode_request(&self, request: &Request) -> Result<Map<String, Value>> {
        let mut body = anthropic_messages::AnthropicMessagesProtocol.encode_request(request)?;
        body.remove("model");
        body.insert(
            "anthropic_version".into(),
            Value::String(VERTEX_ANTHROPIC_VERSION.into()),
        );
        Ok(body)
    }

    fn decode_stream(&self, request: &Request, response: ExecutedResponse) -> EventStream {
        anthropic_messages::AnthropicMessagesProtocol.decode_stream(request, response)
    }
}

// =============================================================================
// 5. Vertex Mistral Chat Protocol (`:streamRawPredict`, omits `prompt_cache_key`)
// =============================================================================

struct VertexMistralProtocol;

impl LanguageProtocol for VertexMistralProtocol {
    fn id(&self) -> &'static str {
        mistral_chat::MistralChatProtocol.id()
    }

    fn path(&self) -> &'static str {
        "/{model}:streamRawPredict"
    }

    fn path_for(&self, request: &Request) -> Cow<'static, str> {
        Cow::Owned(format!("/{}:streamRawPredict", request.model.id()))
    }

    fn encode_request(&self, request: &Request) -> Result<Map<String, Value>> {
        let mut body = mistral_chat::MistralChatProtocol.encode_request(request)?;
        // Vertex validates the body strictly and rejects `prompt_cache_key`.
        body.remove("prompt_cache_key");
        Ok(body)
    }

    fn decode_stream(&self, request: &Request, response: ExecutedResponse) -> EventStream {
        mistral_chat::MistralChatProtocol.decode_stream(request, response)
    }
}
