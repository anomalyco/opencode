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
    ExplicitCacheCapability, HttpOptions, NativeMap, TimeoutOptions, ToolSchemaSanitizer,
    ToolUpdateKind,
};
use crate::schema::request::TextRequest;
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

fn service_tier_header(request: &TextRequest) -> BTreeMap<String, String> {
    let mut headers = BTreeMap::new();
    if let Some(tier) = request
        .native_raw
        .get("serviceTier")
        .and_then(Value::as_str)
    {
        headers.insert(
            "x-vertex-ai-llm-shared-request-type".to_owned(),
            tier.to_owned(),
        );
    }
    headers
}

/// Typed Google Vertex AI provider handle serving Gemini GenerateContent, Interactions,
/// OpenAI Chat/Responses, Anthropic Messages, Mistral, images, decisions, embeddings, speech, and
/// transcription.
///
/// Model constructors return `Result<Model>` because Vertex resolves regional/project/Express
/// endpoints per model ID and validates configuration (e.g. missing project or tuned model
/// under Express Mode) without panicking.
#[derive(Clone)]
pub struct GoogleVertex {
    inner: Provider,
    config: GoogleVertexBuilder,
}

impl std::fmt::Debug for GoogleVertex {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("GoogleVertex")
            .field("inner", &self.inner)
            .finish()
    }
}

impl GoogleVertex {
    fn rebuild(mut self) -> Self {
        self.inner = self.config.build_provider();
        self
    }

    /// Return ID.
    pub fn id(&self) -> &crate::schema::ids::ProviderId {
        self.inner.id()
    }

    /// All model IDs bundled in this provider's models.dev catalog (empty if none).
    pub fn models(&self) -> Vec<&str> {
        self.inner.models()
    }

    /// Return a modified copy with an explicit Express Mode API key (`x-goog-api-key`).
    pub fn api_key(mut self, key: impl Into<Secret>) -> Self {
        let secret = key.into();
        if secret.expose().is_empty() {
            return self;
        }
        self.config.access_token = None;
        self.config.custom_auth = None;
        self.config.api_key = Some(secret);
        self.rebuild()
    }

    /// Return a modified copy that sends no authentication header and disables Express Mode routing
    /// (including ambient `GOOGLE_VERTEX_API_KEY`).
    pub fn no_auth(mut self) -> Self {
        self.config.api_key = None;
        self.config.access_token = None;
        self.config.custom_auth = Some(AuthSource::None);
        self.rebuild()
    }

    /// Return a modified copy replacing the authentication source.
    pub fn auth(mut self, auth: AuthSource) -> Self {
        if matches!(auth, AuthSource::None) {
            return self.no_auth();
        }
        self.config.api_key = None;
        self.config.access_token = None;
        self.config.custom_auth = Some(auth);
        self.rebuild()
    }

    /// Return a modified copy overriding `base_url` while keeping Vertex configuration checks.
    pub fn base_url(mut self, base_url: impl Into<String>) -> Self {
        self.config.base_url = Some(base_url.into());
        self.rebuild()
    }

    /// Return a modified copy with an additional default request header.
    pub fn header(mut self, name: impl Into<String>, value: impl Into<String>) -> Self {
        let name = name.into().to_ascii_lowercase();
        let value = value.into();
        self.config.headers.insert(name.clone(), value.clone());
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

impl AsRef<Provider> for GoogleVertex {
    fn as_ref(&self) -> &Provider {
        &self.inner
    }
}

impl From<GoogleVertex> for Provider {
    fn from(provider: GoogleVertex) -> Self {
        provider.inner
    }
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
    native_defaults: NativeMap,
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

    /// Send no authentication header and disable Express Mode routing (including ambient
    /// `GOOGLE_VERTEX_API_KEY`). Cannot be combined with [`Self::api_key`].
    pub fn no_auth(mut self) -> Self {
        self.custom_auth = Some(AuthSource::None);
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
        let inner = self.build_provider();
        GoogleVertex {
            inner,
            config: self,
        }
    }

    fn build_provider(&self) -> Provider {
        self.build_provider_with_env(&|name| std::env::var(name).ok())
    }

    fn build_provider_with_env(&self, read_env: &dyn Fn(&str) -> Option<String>) -> Provider {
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

        // `apply_custom` only runs when the outer `AuthSource` is `Custom`, so keep `Custom`
        // outermost instead of burying it inside `VertexHybridAuth` (`AuthSource::Async`).
        let express_or_oauth_auth = match (&express_key, &oauth_auth) {
            (None, AuthSource::Custom(inner)) => {
                let inner = inner.clone();
                AuthSource::custom(move |req, override_key| {
                    if let Some(key) = override_key {
                        let raw = crate::provider::validate_explicit_key(PROVIDER_ID, key)?;
                        if !req.headers.contains_key("x-goog-api-key") {
                            req.set_header("x-goog-api-key", raw);
                        }
                        return Ok(());
                    }
                    (inner.0)(req, None)
                })
            }
            _ => AuthSource::async_resolver(Arc::new(VertexHybridAuth {
                express_key: express_key.clone(),
                oauth: oauth_auth.clone(),
            })),
        };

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
                o.request_headers = Some(Arc::new(service_tier_header));
            });

        let interactions_api = Api::language("interactions", Arc::new(VertexInteractionsProtocol))
            .with(|o| {
                o.base_url_fn = Some(interactions_url.clone());
                o.auth = Some(express_or_oauth_auth.clone());
                o.query.insert("alt".into(), "sse".into());
                o.request_headers = Some(Arc::new(service_tier_header));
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
            .http(self.http.clone())
            .native_defaults(self.native_defaults.clone());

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

        for (k, v) in &self.headers {
            builder = builder.header(k.clone(), v.clone());
        }

        #[cfg(feature = "catalog")]
        {
            builder = builder.catalog(crate::catalog::google_vertex());
        }
        builder.build_builtin()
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

    fn media_support(&self) -> Option<crate::MediaSupport> {
        Some(crate::MediaSupport::ALL)
    }

    fn path(&self) -> &'static str {
        "/models/{model}:streamGenerateContent?alt=sse"
    }

    fn path_for(&self, request: &TextRequest) -> Cow<'static, str> {
        let model = request.model.id();
        if is_tuned_model(model) {
            Cow::Owned(format!("/{model}:streamGenerateContent?alt=sse"))
        } else {
            Cow::Owned(format!("/models/{model}:streamGenerateContent?alt=sse"))
        }
    }

    fn sanitizer(&self) -> Option<ToolSchemaSanitizer> {
        Some(ToolSchemaSanitizer::Gemini)
    }

    fn encode_request(&self, request: &TextRequest) -> Result<Map<String, Value>> {
        let mut body = gemini::encode_gemini_body(request)?;
        // Vertex maps `serviceTier` to `x-vertex-ai-llm-shared-request-type` header instead of body.
        body.remove("serviceTier");
        if let Some(labels_obj) = request.native_raw.get("labels").and_then(Value::as_object) {
            let filtered: Map<String, Value> = labels_obj
                .iter()
                .filter_map(|(k, v)| v.as_str().map(|s| (k.clone(), Value::String(s.to_owned()))))
                .collect();
            body.insert("labels".into(), Value::Object(filtered));
        }
        Ok(body)
    }

    fn decode_stream(&self, request: &TextRequest, response: ExecutedResponse) -> EventStream {
        gemini::GeminiProtocol.decode_stream(request, response)
    }

    fn execute_stream<'a>(
        &'a self,
        request: &'a TextRequest,
        compiled: CompiledRequest,
        executor: &'a RequestExecutor,
        timeouts: TimeoutOptions,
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

    fn media_support(&self) -> Option<crate::MediaSupport> {
        google_interactions::GoogleInteractionsProtocol.media_support()
    }

    fn path(&self) -> &'static str {
        "/interactions"
    }

    fn sanitizer(&self) -> Option<ToolSchemaSanitizer> {
        Some(ToolSchemaSanitizer::Gemini)
    }

    fn tool_update_kinds(&self) -> &'static [ToolUpdateKind] {
        google_interactions::GoogleInteractionsProtocol.tool_update_kinds()
    }

    fn tool_update_placeable(&self, request: &TextRequest, index: usize) -> bool {
        google_interactions::GoogleInteractionsProtocol.tool_update_placeable(request, index)
    }

    fn tool_update_declarable(&self, tool: &ToolEntry) -> bool {
        google_interactions::GoogleInteractionsProtocol.tool_update_declarable(tool)
    }

    fn encode_request(&self, request: &TextRequest) -> Result<Map<String, Value>> {
        google_interactions::encode_interactions_body(request)
    }

    fn decode_stream(&self, request: &TextRequest, response: ExecutedResponse) -> EventStream {
        google_interactions::GoogleInteractionsProtocol.decode_stream(request, response)
    }

    fn execute_stream<'a>(
        &'a self,
        request: &'a TextRequest,
        compiled: CompiledRequest,
        executor: &'a RequestExecutor,
        timeouts: TimeoutOptions,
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

    fn media_support(&self) -> Option<crate::MediaSupport> {
        anthropic_messages::AnthropicMessagesProtocol.media_support()
    }

    fn path(&self) -> &'static str {
        "/{model}:streamRawPredict"
    }

    fn path_for(&self, request: &TextRequest) -> Cow<'static, str> {
        Cow::Owned(format!("/{}:streamRawPredict", request.model.id()))
    }

    fn fixed_headers(&self) -> &'static [(&'static str, &'static str)] {
        anthropic_messages::AnthropicMessagesProtocol.fixed_headers()
    }

    fn extra_headers(
        &self,
        request: &TextRequest,
        body: &Map<String, Value>,
        existing_headers: &BTreeMap<String, String>,
    ) -> BTreeMap<String, String> {
        anthropic_messages::AnthropicMessagesProtocol.extra_headers(request, body, existing_headers)
    }

    fn supports_effort_updates(&self, request: &TextRequest) -> bool {
        anthropic_messages::AnthropicMessagesProtocol.supports_effort_updates(request)
    }

    fn tool_update_kinds(&self) -> &'static [ToolUpdateKind] {
        anthropic_messages::AnthropicMessagesProtocol.tool_update_kinds()
    }

    fn tool_update_placeable(&self, request: &TextRequest, index: usize) -> bool {
        anthropic_messages::AnthropicMessagesProtocol.tool_update_placeable(request, index)
    }

    fn encode_request(&self, request: &TextRequest) -> Result<Map<String, Value>> {
        let mut body = anthropic_messages::AnthropicMessagesProtocol.encode_request(request)?;
        body.remove("model");
        body.insert(
            "anthropic_version".into(),
            Value::String(VERTEX_ANTHROPIC_VERSION.into()),
        );
        Ok(body)
    }

    fn decode_stream(&self, request: &TextRequest, response: ExecutedResponse) -> EventStream {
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

    fn media_support(&self) -> Option<crate::MediaSupport> {
        mistral_chat::MistralChatProtocol.media_support()
    }

    fn path(&self) -> &'static str {
        "/{model}:streamRawPredict"
    }

    fn path_for(&self, request: &TextRequest) -> Cow<'static, str> {
        Cow::Owned(format!("/{}:streamRawPredict", request.model.id()))
    }

    fn encode_request(&self, request: &TextRequest) -> Result<Map<String, Value>> {
        let mut body = mistral_chat::MistralChatProtocol.encode_request(request)?;
        // Vertex validates the body strictly and rejects `prompt_cache_key`.
        body.remove("prompt_cache_key");
        Ok(body)
    }

    fn decode_stream(&self, request: &TextRequest, response: ExecutedResponse) -> EventStream {
        mistral_chat::MistralChatProtocol.decode_stream(request, response)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::Client;

    #[test]
    fn post_build_api_key_enables_express_mode_and_x_goog_api_key() {
        let client = Client::default();
        let gv = GoogleVertex::from_env()
            .header("x-trace", "1")
            .api_key("express-key");
        let model = gv.model("gemini-2.5-flash").unwrap();
        assert_eq!(model.base_url(), Some(EXPRESS_BASE_URL));
        let compiled = client
            .compile_request(&TextRequest::prompt(model, "hi"))
            .unwrap();
        assert_eq!(
            compiled
                .http_request
                .headers
                .get("x-goog-api-key")
                .map(String::as_str),
            Some("express-key")
        );
        assert!(!compiled.http_request.headers.contains_key("authorization"));
        assert_eq!(
            compiled
                .http_request
                .headers
                .get("x-trace")
                .map(String::as_str),
            Some("1")
        );

        // Express Mode validation applies to post-build `api_key`.
        assert!(gv.model("endpoints/123").is_err());
        assert!(gv.messages("claude-sonnet-4-6").is_err());
        // Post-build `api_key` replaces prior `access_token` or custom `auth` (last call wins),
        // while `GoogleVertexBuilder` still rejects combining them at build time.
        for replaced in [
            GoogleVertex::builder()
                .access_token("tok")
                .build()
                .api_key("express-key"),
            GoogleVertex::builder()
                .auth(AuthSource::bearer("tok"))
                .build()
                .api_key("express-key"),
        ] {
            let m = replaced.model("gemini-2.5-flash").unwrap();
            assert_eq!(m.base_url(), Some(EXPRESS_BASE_URL));
            assert_eq!(
                m.auth().resolve(PROVIDER_ID, None).unwrap(),
                Some(("x-goog-api-key".to_owned(), "express-key".to_owned()))
            );
        }

        // `.no_auth().api_key("k")` re-enables Express Mode cleanly.
        let rekeyed = GoogleVertex::from_env()
            .no_auth()
            .api_key("rekeyed")
            .model("gemini-2.5-flash")
            .unwrap();
        assert_eq!(rekeyed.base_url(), Some(EXPRESS_BASE_URL));
        assert_eq!(
            rekeyed.auth().resolve(PROVIDER_ID, None).unwrap(),
            Some(("x-goog-api-key".to_owned(), "rekeyed".to_owned()))
        );
    }

    #[test]
    fn post_build_base_url_preserves_config_validation() {
        let conflict = GoogleVertex::builder()
            .api_key("k")
            .access_token("tok")
            .build()
            .base_url("https://proxy.test");
        assert!(conflict.model("gemini-2.5-flash").is_err());

        let express = GoogleVertex::builder()
            .api_key("k")
            .build()
            .header("x-trace", "2")
            .base_url("https://proxy.test");
        assert!(express.model("endpoints/123").is_err());
        assert!(express.messages("claude-sonnet-4-6").is_err());

        let ok = express.model("gemini-2.5-flash").unwrap();
        assert_eq!(ok.base_url(), Some("https://proxy.test"));
        assert_eq!(ok.headers().get("x-trace").map(String::as_str), Some("2"));
    }

    #[test]
    fn post_build_no_auth_drops_express_mode_routing() {
        let with_project = GoogleVertex::builder()
            .project("proj")
            .location("us-central1")
            .api_key("k")
            .build()
            .no_auth();
        let model = with_project.model("gemini-2.5-flash").unwrap();
        assert_eq!(
            model.base_url(),
            Some(
                "https://us-central1-aiplatform.googleapis.com/v1beta1/projects/proj/locations/us-central1/publishers/google"
            )
        );
        assert_eq!(model.auth().resolve(PROVIDER_ID, None).unwrap(), None);
        assert_eq!(
            model
                .auth()
                .resolve(PROVIDER_ID, Some(&Secret::new("req-k")))
                .unwrap(),
            Some(("x-goog-api-key".to_owned(), "req-k".to_owned()))
        );

        // Ambient `GOOGLE_VERTEX_API_KEY` Express Mode routing is also dropped by `.no_auth()`.
        let fake_env = |name: &str| match name {
            "GOOGLE_VERTEX_API_KEY" => Some("ambient-secret".to_owned()),
            "GOOGLE_VERTEX_PROJECT" => Some("env-proj".to_owned()),
            _ => None,
        };
        let config = GoogleVertexBuilder::default();
        let initial = GoogleVertex {
            inner: config.build_provider_with_env(&fake_env),
            config,
        };
        assert_eq!(
            initial.model("gemini-2.5-flash").unwrap().base_url(),
            Some(EXPRESS_BASE_URL)
        );
        let cleared = initial.no_auth();
        let rebuilt = cleared.config.build_provider_with_env(&fake_env);
        let rebuilt_model = rebuilt.try_model("gemini-2.5-flash").unwrap();
        assert_eq!(
            rebuilt_model.base_url(),
            Some(
                "https://aiplatform.googleapis.com/v1beta1/projects/env-proj/locations/global/publishers/google"
            )
        );
        assert_eq!(
            rebuilt_model.auth().resolve(PROVIDER_ID, None).unwrap(),
            None
        );

        // `Debug` does not leak configured credentials or URL userinfo.
        let secret_gv = GoogleVertex::builder()
            .api_key("VERTEX-SECRET-KEY")
            .base_url("https://user:URL-SECRET@vertex.test")
            .header("authorization", "Bearer HDR-SECRET")
            .build();
        let dbg = format!("{secret_gv:?}");
        assert!(!dbg.contains("VERTEX-SECRET-KEY"));
        assert!(!dbg.contains("URL-SECRET"));
        assert!(!dbg.contains("HDR-SECRET"));
    }

    #[test]
    fn builder_no_auth_disables_express_mode_and_rejects_api_key() {
        let fake_env = |name: &str| match name {
            "GOOGLE_VERTEX_API_KEY" => Some("ambient-secret".to_owned()),
            "GOOGLE_VERTEX_PROJECT" => Some("env-proj".to_owned()),
            _ => None,
        };
        let provider = GoogleVertex::builder()
            .no_auth()
            .build_provider_with_env(&fake_env);
        let model = provider.try_model("gemini-2.5-flash").unwrap();
        assert_eq!(
            model.base_url(),
            Some(
                "https://aiplatform.googleapis.com/v1beta1/projects/env-proj/locations/global/publishers/google"
            )
        );
        assert_eq!(model.auth().resolve(PROVIDER_ID, None).unwrap(), None);
        assert_eq!(
            model
                .auth()
                .resolve(PROVIDER_ID, Some(&Secret::new("req-k")))
                .unwrap(),
            Some(("x-goog-api-key".to_owned(), "req-k".to_owned()))
        );

        for conflict in [
            GoogleVertex::builder().api_key("k").no_auth().build(),
            GoogleVertex::builder().no_auth().api_key("k").build(),
        ] {
            let err = conflict.model("gemini-2.5-flash").unwrap_err();
            assert!(
                matches!(err.reason(), AiErrorReason::ProviderConfiguration { .. }),
                "expected ProviderConfiguration, got {err:?}"
            );
        }
    }

    #[test]
    fn service_tier_header_yields_to_request_http_headers() {
        let client = Client::default();
        let gv = GoogleVertex::builder()
            .api_key("k")
            .service_tier("flex")
            .build();
        for model in [
            gv.gemini("gemini-2.5-flash").unwrap(),
            gv.interactions("gemini-3.8-flash").unwrap(),
        ] {
            let default_req = client
                .compile_request(&TextRequest::prompt(model.clone(), "hi"))
                .unwrap();
            assert_eq!(
                default_req
                    .http_request
                    .headers
                    .get("x-vertex-ai-llm-shared-request-type")
                    .map(String::as_str),
                Some("flex")
            );
            let override_req = client
                .compile_request(
                    &TextRequest::prompt(model, "hi").http(
                        HttpOptions::default()
                            .header("x-vertex-ai-llm-shared-request-type", "priority"),
                    ),
                )
                .unwrap();
            assert_eq!(
                override_req
                    .http_request
                    .headers
                    .get("x-vertex-ai-llm-shared-request-type")
                    .map(String::as_str),
                Some("priority")
            );
        }
    }

    #[test]
    fn custom_auth_runs_on_express_capable_apis_and_yields_to_request_api_key() {
        let client = Client::default();
        let make_custom = || {
            AuthSource::custom(|req, _| {
                req.set_header("x-custom-auth", "signed");
                Ok(())
            })
        };
        for gv in [
            GoogleVertex::builder()
                .project("p")
                .auth(make_custom())
                .build(),
            GoogleVertex::builder()
                .project("p")
                .build()
                .auth(make_custom()),
        ] {
            let model = gv.model("gemini-2.5-pro").unwrap();
            let req = client
                .compile_request(&TextRequest::prompt(model.clone(), "hi"))
                .unwrap();
            assert_eq!(
                req.http_request
                    .headers
                    .get("x-custom-auth")
                    .map(String::as_str),
                Some("signed")
            );
            assert!(!req.http_request.headers.contains_key("x-goog-api-key"));

            let overridden = client
                .compile_request(&TextRequest::prompt(model, "hi").api_key("r"))
                .unwrap();
            assert_eq!(
                overridden
                    .http_request
                    .headers
                    .get("x-goog-api-key")
                    .map(String::as_str),
                Some("r")
            );
            assert!(
                !overridden
                    .http_request
                    .headers
                    .contains_key("x-custom-auth")
            );
        }
    }

    #[test]
    fn omits_cache_control_when_cache_is_none() {
        use crate::schema::options::CachePolicy;

        let client = Client::default();
        let gv = GoogleVertex::builder()
            .project("p")
            .location("global")
            .access_token("tok")
            .build();

        let gemini_req = client
            .compile_request(
                &TextRequest::prompt(gv.gemini("gemini-2.5-flash").unwrap(), "hi")
                    .cache(CachePolicy::None),
            )
            .unwrap();
        assert!(!gemini_req.body.contains_key("cacheControl"));
        assert!(!gemini_req.body.contains_key("generationConfig"));

        let interactions_req = client
            .compile_request(
                &TextRequest::prompt(gv.interactions("gemini-3.8-flash").unwrap(), "hi")
                    .cache(CachePolicy::None),
            )
            .unwrap();
        assert!(!interactions_req.body.contains_key("cache_control"));
        assert!(
            interactions_req
                .body
                .get("generation_config")
                .and_then(|v| v.get("cache_control"))
                .is_none()
        );
    }
}
