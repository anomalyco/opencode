//! Google Vertex AI provider (`google_vertex::provider()`).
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
use std::collections::{BTreeMap, HashMap, VecDeque};
use std::sync::Arc;

use futures_util::StreamExt;
use serde_json::{Map, Value, json};

use crate::api::{Api, BaseUrlFn, CompiledRequest, LanguageProtocol};
use crate::auth::google_adc::GoogleAdcAuth;
use crate::classify::{ProviderFailureInput, classify_provider_failure, reported_code};
use crate::client::RunOptions;
use crate::error::{AiError, AiErrorReason, HttpContext, ProviderProblem, Result};
use crate::protocols::shared::{
    flatten_tools, json_number_f64, subtract_tokens, tool_call_from_json_text, tool_result_text,
    total_tokens, wrap_system_update,
};
use crate::protocols::{anthropic_messages, gemini, google_interactions, openai_chat};
use crate::provider::{AuthResolver, AuthSource, Model, ModelDefinition, Provider};
use crate::schema::events::{
    EventStream, FinishEvent, RawEvent, ReasoningDeltaEvent, ReasoningEndEvent,
    ReasoningStartEvent, StreamEvent, TextDeltaEvent, TextEndEvent, TextStartEvent, ToolCallEvent,
    ToolInputDeltaEvent, ToolInputEndEvent, ToolInputStartEvent, Usage,
};
use crate::schema::finish::{FinishDetails, FinishReason};
use crate::schema::messages::{AssistantContentPart, Message, UserContentPart};
use crate::schema::options::{
    ExplicitCacheCapability, HttpOptions, NativeMetadata, NativeOptions, TimeoutConfig,
    ToolSchemaSanitizer, ToolUpdateKind, deep_merge_json,
};
use crate::schema::request::Request;
use crate::schema::tools::{ToolChoice, ToolDefinition, ToolEntry};
use crate::secret::Secret;
use crate::transport::sse::{SseOptions, SseStream};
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

const VERTEX_GEMINI_NATIVE_KEYS: &[&str] = &[
    "cachedContent",
    "safetySettings",
    "serviceTier",
    "thinkingConfig",
    "labels",
];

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
    AiError::new(AiErrorReason::ProviderConfiguration {
        message: message.into(),
        provider: PROVIDER_ID.into(),
    })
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
    /// OpenAI Chat/Responses, Anthropic Messages, Mistral, images, embeddings, speech, and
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
            .try_image_with(model_id, ModelDefinition::api("google-interactions-images"))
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
        self.api_key = Some(key.into());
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

    /// Set native.
    pub fn native(mut self, defaults: impl Into<NativeOptions>) -> Self {
        deep_merge_json(&mut self.native_defaults, defaults.into());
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

        let responses_api =
            Api::language("responses", Arc::new(VertexResponsesProtocol)).with(|o| {
                o.base_url_fn = Some(make_oauth_url("Responses", openapi_url));
                o.auth = Some(oauth_auth.clone());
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
                let raw = key.expose();
                if raw.trim().is_empty() {
                    return Err(AiError::new(AiErrorReason::Authentication {
                        message: "Explicit API key is empty".into(),
                        body: None,
                        http: None,
                        code: Some(format!("missing_{provider}_api_key")),
                    }));
                }
                return Ok(vec![("x-goog-api-key".into(), raw.to_owned())]);
            }
            if let Some(key) = &self.express_key {
                let raw = key.expose();
                if raw.trim().is_empty() {
                    return Err(AiError::new(AiErrorReason::Authentication {
                        message: "Explicit API key is empty".into(),
                        body: None,
                        http: None,
                        code: Some(format!("missing_{provider}_api_key")),
                    }));
                }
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
            let raw = key.expose();
            if raw.trim().is_empty() {
                return Err(AiError::new(AiErrorReason::Authentication {
                    message: "Explicit API key is empty".into(),
                    body: None,
                    http: None,
                    code: Some(format!("missing_{provider}_api_key")),
                }));
            }
            return Ok(vec![("x-goog-api-key".into(), raw.to_owned())]);
        }
        if let Some(key) = &self.express_key {
            let raw = key.expose();
            if raw.trim().is_empty() {
                return Err(AiError::new(AiErrorReason::Authentication {
                    message: "Explicit API key is empty".into(),
                    body: None,
                    http: None,
                    code: Some(format!("missing_{provider}_api_key")),
                }));
            }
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

    fn native_keys(&self) -> &'static [&'static str] {
        VERTEX_GEMINI_NATIVE_KEYS
    }

    fn native_field(&self) -> Option<&'static str> {
        Some("generationConfig")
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

    fn native_keys(&self) -> &'static [&'static str] {
        google_interactions::NATIVE_KEYS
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

    fn native_keys(&self) -> &'static [&'static str] {
        anthropic_messages::AnthropicMessagesProtocol.native_keys()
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
// 4. Vertex OpenAI Responses Protocol (`/responses`, stateless `store: false`)
// =============================================================================

const VERTEX_RESPONSES_NATIVE_KEYS: &[&str] = &[
    "store",
    "reasoningEffort",
    "reasoningSummary",
    "textVerbosity",
    "serviceTier",
    "parallelToolCalls",
    "metadata",
    "include",
    "previousResponseId",
];

struct VertexResponsesProtocol;

impl LanguageProtocol for VertexResponsesProtocol {
    fn id(&self) -> &'static str {
        "open-responses"
    }

    fn path(&self) -> &'static str {
        "/responses"
    }

    fn native_keys(&self) -> &'static [&'static str] {
        VERTEX_RESPONSES_NATIVE_KEYS
    }

    fn encode_request(&self, request: &Request) -> Result<Map<String, Value>> {
        let definitions = flatten_tools(&request.tools);
        let mut body = Map::new();
        body.insert(
            "model".into(),
            Value::String(request.model.id().as_str().to_owned()),
        );
        body.insert("stream".into(), Value::Bool(true));
        body.insert(
            "store".into(),
            Value::Bool(
                request
                    .native
                    .get("store")
                    .and_then(Value::as_bool)
                    .unwrap_or(false),
            ),
        );

        let mut input = Vec::new();
        if !request.system.is_empty() {
            let text = request
                .system
                .iter()
                .map(|p| p.text.as_str())
                .collect::<Vec<_>>()
                .join("\n");
            body.insert("instructions".into(), Value::String(text));
        }

        for msg in &request.messages {
            match msg {
                Message::System(sys) => {
                    if !sys.content.is_empty() {
                        input.push(json!({
                            "role": "user",
                            "content": [{ "type": "input_text", "text": wrap_system_update(&sys.content) }],
                        }));
                    }
                }
                Message::User(user) => {
                    let mut content = Vec::new();
                    for p in &user.content {
                        match p {
                            UserContentPart::Text(t) => {
                                content.push(json!({ "type": "input_text", "text": t.text }));
                            }
                            UserContentPart::Media(m) => {
                                let url = m.media.wire_url().ok_or_else(|| {
                                    AiError::invalid_request(
                                        "Vertex Responses requires inline media or a URL",
                                    )
                                })?;
                                if m.media.media_type.eq_ignore_ascii_case("application/pdf") {
                                    content.push(json!({
                                        "type": "input_file",
                                        "filename": m.filename.as_deref().unwrap_or("document.pdf"),
                                        "file_data": url,
                                    }));
                                } else {
                                    content.push(json!({
                                        "type": "input_image",
                                        "image_url": url,
                                    }));
                                }
                            }
                        }
                    }
                    input.push(json!({ "role": "user", "content": content }));
                }
                Message::Assistant(assistant) => {
                    let mut text_parts = Vec::new();
                    for p in &assistant.content {
                        match p {
                            AssistantContentPart::Text(t) => {
                                text_parts.push(json!({ "type": "output_text", "text": t.text }));
                            }
                            AssistantContentPart::ToolCall(c) => {
                                if !text_parts.is_empty() {
                                    input.push(json!({
                                        "role": "assistant",
                                        "content": std::mem::take(&mut text_parts),
                                    }));
                                }
                                input.push(json!({
                                    "type": "function_call",
                                    "call_id": c.id,
                                    "name": c.name,
                                    "arguments": serde_json::to_string(&c.input).unwrap_or_else(|_| "{}".into()),
                                }));
                            }
                            _ => {}
                        }
                    }
                    if !text_parts.is_empty() {
                        input.push(json!({ "role": "assistant", "content": text_parts }));
                    }
                }
                Message::Tool(tool_msg) => {
                    for tr in &tool_msg.content {
                        input.push(json!({
                            "type": "function_call_output",
                            "call_id": tr.id,
                            "output": tool_result_text(tr),
                        }));
                    }
                }
            }
        }
        body.insert("input".into(), Value::Array(input));

        if !definitions.is_empty() {
            let tools: Vec<Value> = definitions
                .iter()
                .map(|t| {
                    json!({
                        "type": "function",
                        "name": t.name,
                        "description": t.description,
                        "parameters": t.input_schema,
                        "strict": false,
                    })
                })
                .collect();
            body.insert("tools".into(), Value::Array(tools));
        }

        if !definitions.is_empty()
            && let Some(choice) = &request.tool_choice
        {
            let tc = match choice {
                ToolChoice::Auto { .. } => Value::String("auto".into()),
                ToolChoice::None => Value::String("none".into()),
                ToolChoice::Required { .. } => Value::String("required".into()),
                ToolChoice::Tool { name, .. } => json!({ "type": "function", "name": name }),
            };
            body.insert("tool_choice".into(), tc);
        }

        if let Some(max_tokens) = request.max_tokens {
            body.insert("max_output_tokens".into(), Value::Number(max_tokens.into()));
        }
        if let Some(temp) = request.temperature.and_then(json_number_f64) {
            body.insert("temperature".into(), temp);
        }
        if let Some(top_p) = request.top_p.and_then(json_number_f64) {
            body.insert("top_p".into(), top_p);
        }

        Ok(body)
    }

    fn decode_stream(&self, request: &Request, response: ExecutedResponse) -> EventStream {
        let metadata_key = request.model.metadata_key().to_owned();
        let include_raw = request.include_raw;
        let http = HttpContext {
            url: request.model.base_url().unwrap_or_default().to_owned(),
            status: response.status,
            headers: response.headers.clone(),
        };
        let sse = SseStream::new(response.body, SseOptions::default());

        struct State {
            metadata_key: String,
            http: HttpContext,
            open_text: Option<String>,
            open_reasoning: Option<String>,
            tools: HashMap<String, (String, String, String)>,
            has_tool_calls: bool,
            finished: bool,
        }

        let state = State {
            metadata_key,
            http,
            open_text: None,
            open_reasoning: None,
            tools: HashMap::new(),
            has_tool_calls: false,
            finished: false,
        };

        let stream = futures_util::stream::unfold(
            (sse, state, VecDeque::<StreamEvent>::new(), include_raw),
            |(mut sse, mut st, mut pending, include_raw)| async move {
                loop {
                    if let Some(ev) = pending.pop_front() {
                        return Some((Ok(ev), (sse, st, pending, include_raw)));
                    }
                    if st.finished {
                        return None;
                    }
                    match sse.next().await {
                        Some(Ok(frame)) => {
                            let val: Value = match serde_json::from_str(&frame.data) {
                                Ok(v) => v,
                                Err(err) => {
                                    st.finished = true;
                                    return Some((
                                        Err(AiError::invalid_output(
                                            "open-responses",
                                            format!("Invalid JSON in Vertex Responses SSE: {err}"),
                                            Some(frame.data),
                                        )),
                                        (sse, st, pending, include_raw),
                                    ));
                                }
                            };
                            if include_raw {
                                pending.push_back(StreamEvent::Raw(RawEvent { data: val.clone() }));
                            }
                            let ty = val.get("type").and_then(Value::as_str).unwrap_or("");
                            match ty {
                                "response.output_item.added" => {
                                    if let Some(item) = val.get("item").and_then(Value::as_object) {
                                        let item_ty =
                                            item.get("type").and_then(Value::as_str).unwrap_or("");
                                        let item_id = item
                                            .get("id")
                                            .and_then(Value::as_str)
                                            .unwrap_or("item-0")
                                            .to_owned();
                                        if item_ty == "message" {
                                            st.open_text = Some(item_id.clone());
                                            pending.push_back(StreamEvent::TextStart(
                                                TextStartEvent {
                                                    id: item_id,
                                                    native: None,
                                                },
                                            ));
                                        } else if item_ty == "function_call" {
                                            let call_id = item
                                                .get("call_id")
                                                .and_then(Value::as_str)
                                                .unwrap_or(&item_id)
                                                .to_owned();
                                            let name = item
                                                .get("name")
                                                .and_then(Value::as_str)
                                                .unwrap_or("")
                                                .to_owned();
                                            st.has_tool_calls = true;
                                            st.tools.insert(
                                                item_id,
                                                (call_id.clone(), name.clone(), String::new()),
                                            );
                                            pending.push_back(StreamEvent::ToolInputStart(
                                                ToolInputStartEvent {
                                                    id: call_id,
                                                    name,
                                                    namespace: None,
                                                    provider_executed: None,
                                                    native: None,
                                                },
                                            ));
                                        }
                                    }
                                }
                                "response.output_text.delta" => {
                                    let id = val
                                        .get("item_id")
                                        .and_then(Value::as_str)
                                        .map(str::to_owned)
                                        .or_else(|| st.open_text.clone())
                                        .unwrap_or_else(|| "text-0".into());
                                    if st.open_text.is_none() {
                                        st.open_text = Some(id.clone());
                                        pending.push_back(StreamEvent::TextStart(TextStartEvent {
                                            id: id.clone(),
                                            native: None,
                                        }));
                                    }
                                    if let Some(delta) = val.get("delta").and_then(Value::as_str) {
                                        pending.push_back(StreamEvent::TextDelta(TextDeltaEvent {
                                            id,
                                            text: delta.to_owned(),
                                            native: None,
                                        }));
                                    }
                                }
                                "response.reasoning_summary_text.delta" => {
                                    let id = val
                                        .get("item_id")
                                        .and_then(Value::as_str)
                                        .map(str::to_owned)
                                        .or_else(|| st.open_reasoning.clone())
                                        .unwrap_or_else(|| "reasoning-0".into());
                                    if st.open_reasoning.is_none() {
                                        st.open_reasoning = Some(id.clone());
                                        pending.push_back(StreamEvent::ReasoningStart(
                                            ReasoningStartEvent {
                                                id: id.clone(),
                                                native: None,
                                            },
                                        ));
                                    }
                                    if let Some(delta) = val.get("delta").and_then(Value::as_str) {
                                        pending.push_back(StreamEvent::ReasoningDelta(
                                            ReasoningDeltaEvent {
                                                id,
                                                text: delta.to_owned(),
                                                native: None,
                                            },
                                        ));
                                    }
                                }
                                "response.function_call_arguments.delta" => {
                                    let item_id =
                                        val.get("item_id").and_then(Value::as_str).unwrap_or("");
                                    if let Some((call_id, name, args)) = st.tools.get_mut(item_id)
                                        && let Some(delta) =
                                            val.get("delta").and_then(Value::as_str)
                                    {
                                        args.push_str(delta);
                                        pending.push_back(StreamEvent::ToolInputDelta(
                                            ToolInputDeltaEvent {
                                                id: call_id.clone(),
                                                name: name.clone(),
                                                namespace: None,
                                                text: delta.to_owned(),
                                                input: None,
                                            },
                                        ));
                                    }
                                }
                                "response.output_item.done" => {
                                    if let Some(item) = val.get("item").and_then(Value::as_object) {
                                        let item_id =
                                            item.get("id").and_then(Value::as_str).unwrap_or("");
                                        if let Some((call_id, name, args)) =
                                            st.tools.remove(item_id)
                                        {
                                            pending.push_back(StreamEvent::ToolInputEnd(
                                                ToolInputEndEvent {
                                                    id: call_id.clone(),
                                                    name: name.clone(),
                                                    namespace: None,
                                                    native: None,
                                                },
                                            ));
                                            pending.push_back(tool_call_from_json_text(
                                                call_id, name, None, args, None, None,
                                            ));
                                        }
                                    }
                                }
                                "response.completed" | "response.incomplete" => {
                                    st.finished = true;
                                    if let Some(id) = st.open_reasoning.take() {
                                        pending.push_back(StreamEvent::ReasoningEnd(
                                            ReasoningEndEvent {
                                                id,
                                                text: None,
                                                native: None,
                                            },
                                        ));
                                    }
                                    if let Some(id) = st.open_text.take() {
                                        pending.push_back(StreamEvent::TextEnd(TextEndEvent {
                                            id,
                                            text: None,
                                            native: None,
                                        }));
                                    }
                                    let reason = if ty == "response.incomplete" {
                                        FinishReason::Length
                                    } else if st.has_tool_calls {
                                        FinishReason::ToolCalls
                                    } else {
                                        FinishReason::Stop
                                    };
                                    let usage = val
                                        .get("response")
                                        .and_then(|r| r.get("usage"))
                                        .and_then(Value::as_object)
                                        .map(|u| {
                                            let input =
                                                u.get("input_tokens").and_then(Value::as_u64);
                                            let output =
                                                u.get("output_tokens").and_then(Value::as_u64);
                                            let cached = u
                                                .get("input_tokens_details")
                                                .and_then(|d| d.get("cached_tokens"))
                                                .and_then(Value::as_u64);
                                            let reasoning = u
                                                .get("output_tokens_details")
                                                .and_then(|d| d.get("reasoning_tokens"))
                                                .and_then(Value::as_u64);
                                            let mut native = NativeMetadata::new();
                                            native.insert(st.metadata_key.clone(), u.clone());
                                            Usage {
                                                context_tokens: None,
                                                input_tokens: input,
                                                output_tokens: output,
                                                non_cached_input_tokens: subtract_tokens(
                                                    input, cached,
                                                ),
                                                cache_read_input_tokens: cached,
                                                cache_write_input_tokens: None,
                                                reasoning_tokens: reasoning,
                                                total_tokens: total_tokens(
                                                    input,
                                                    output,
                                                    u.get("total_tokens").and_then(Value::as_u64),
                                                ),
                                                web_searches: None,
                                                cost: None,
                                                native: Some(native),
                                                ..Usage::default()
                                            }
                                        });
                                    pending.push_back(StreamEvent::Finish(FinishEvent {
                                        finish: FinishDetails::new(reason),
                                        usage,
                                        message: None,
                                        native: None,
                                    }));
                                }
                                "response.failed" | "error" => {
                                    st.finished = true;
                                    let msg = val
                                        .get("response")
                                        .and_then(|r| r.get("error"))
                                        .or_else(|| val.get("error"))
                                        .and_then(|e| e.get("message"))
                                        .and_then(Value::as_str)
                                        .unwrap_or("Vertex Responses stream error")
                                        .to_owned();
                                    let err = AiError::new(classify_provider_failure(
                                        ProviderFailureInput {
                                            message: msg,
                                            status: None,
                                            raw_body: Some(frame.data),
                                            data: Some(val),
                                            http: Some(st.http.clone()),
                                            retry_after_ms: None,
                                            rate_limit: None,
                                        },
                                    ));
                                    return Some((Err(err), (sse, st, pending, include_raw)));
                                }
                                _ => {}
                            }
                        }
                        Some(Err(err)) => {
                            st.finished = true;
                            return Some((Err(err), (sse, st, pending, include_raw)));
                        }
                        None => {
                            st.finished = true;
                            return Some((
                                Err(AiError::new(AiErrorReason::Provider {
                                    message:
                                        "Vertex Responses stream ended without response.completed"
                                            .into(),
                                    body: None,
                                    http: Some(st.http.clone()),
                                    code: None,
                                    problem: ProviderProblem::IncompleteStream,
                                    retry_after_ms: None,
                                })),
                                (sse, st, pending, include_raw),
                            ));
                        }
                    }
                }
            },
        );
        EventStream::new(stream)
    }
}

// =============================================================================
// 5. Vertex Mistral Chat Protocol (`:streamRawPredict`, omits `prompt_cache_key`)
// =============================================================================

const VERTEX_MISTRAL_NATIVE_KEYS: &[&str] = &[
    "safePrompt",
    "documentImageLimit",
    "documentPageLimit",
    "parallelToolCalls",
    "reasoningEffort",
    "promptMode",
    "promptCacheKey",
];

fn normalize_mistral_tool_id(id: &str) -> String {
    let mut cleaned: String = id
        .chars()
        .filter(char::is_ascii_alphanumeric)
        .take(9)
        .collect();
    while cleaned.len() < 9 {
        cleaned.push('0');
    }
    cleaned
}

struct VertexMistralProtocol;

impl LanguageProtocol for VertexMistralProtocol {
    fn id(&self) -> &'static str {
        "mistral-chat"
    }

    fn path(&self) -> &'static str {
        "/{model}:streamRawPredict"
    }

    fn path_for(&self, request: &Request) -> Cow<'static, str> {
        Cow::Owned(format!("/{}:streamRawPredict", request.model.id()))
    }

    fn native_keys(&self) -> &'static [&'static str] {
        VERTEX_MISTRAL_NATIVE_KEYS
    }

    fn encode_request(&self, request: &Request) -> Result<Map<String, Value>> {
        if request.native.contains_key("reasoningEffort")
            && request.native.contains_key("promptMode")
        {
            return Err(AiError::invalid_request(
                "Mistral Chat reasoningEffort and promptMode provider options are mutually exclusive",
            ));
        }
        let definitions = flatten_tools(&request.tools);
        let mut messages = Vec::new();
        if !request.system.is_empty() {
            if request.system.len() == 1 {
                messages.push(json!({ "role": "system", "content": request.system[0].text }));
            } else {
                let parts: Vec<Value> = request
                    .system
                    .iter()
                    .map(|p| json!({ "type": "text", "text": p.text }))
                    .collect();
                messages.push(json!({ "role": "system", "content": parts }));
            }
        }
        for msg in &request.messages {
            match msg {
                Message::System(sys) => {
                    if !sys.content.is_empty() {
                        messages.push(
                            json!({ "role": "user", "content": wrap_system_update(&sys.content) }),
                        );
                    }
                }
                Message::User(user) => {
                    if user
                        .content
                        .iter()
                        .all(|p| matches!(p, UserContentPart::Text(_)))
                    {
                        let text: String = user
                            .content
                            .iter()
                            .filter_map(|p| match p {
                                UserContentPart::Text(t) => Some(t.text.as_str()),
                                _ => None,
                            })
                            .collect();
                        messages.push(json!({ "role": "user", "content": text }));
                    } else {
                        let mut parts = Vec::new();
                        for p in &user.content {
                            match p {
                                UserContentPart::Text(t) => {
                                    parts.push(json!({ "type": "text", "text": t.text }));
                                }
                                UserContentPart::Media(m) => {
                                    let url = m.media.wire_url().ok_or_else(|| {
                                        AiError::invalid_request(
                                            "Mistral Chat requires inline media or a URL",
                                        )
                                    })?;
                                    let mime = m.media.media_type.to_ascii_lowercase();
                                    if mime.starts_with("image/") {
                                        parts
                                            .push(json!({ "type": "image_url", "image_url": url }));
                                    } else if mime == "application/pdf" {
                                        parts.push(
                                            json!({ "type": "document_url", "document_url": url }),
                                        );
                                    } else {
                                        return Err(AiError::invalid_request(format!(
                                            "Mistral Chat does not support media type {}",
                                            m.media.media_type
                                        )));
                                    }
                                }
                            }
                        }
                        messages.push(json!({ "role": "user", "content": parts }));
                    }
                }
                Message::Assistant(assistant) => {
                    let mut text = String::new();
                    let mut tool_calls = Vec::new();
                    for p in &assistant.content {
                        match p {
                            AssistantContentPart::Text(t) => text.push_str(&t.text),
                            AssistantContentPart::ToolCall(c) => {
                                tool_calls.push(json!({
                                    "id": normalize_mistral_tool_id(&c.id),
                                    "type": "function",
                                    "function": {
                                        "name": c.name,
                                        "arguments": serde_json::to_string(&c.input).unwrap_or_else(|_| "{}".into()),
                                    },
                                }));
                            }
                            _ => {}
                        }
                    }
                    if tool_calls.is_empty() && text.trim().is_empty() {
                        continue;
                    }
                    let mut obj = Map::new();
                    obj.insert("role".into(), Value::String("assistant".into()));
                    obj.insert("content".into(), Value::String(text));
                    if !tool_calls.is_empty() {
                        obj.insert("tool_calls".into(), Value::Array(tool_calls));
                    }
                    messages.push(Value::Object(obj));
                }
                Message::Tool(tool_msg) => {
                    for tr in &tool_msg.content {
                        messages.push(json!({
                            "role": "tool",
                            "tool_call_id": normalize_mistral_tool_id(&tr.id),
                            "name": tr.name,
                            "content": tool_result_text(tr),
                        }));
                    }
                }
            }
        }
        if let Some(last) = messages.last_mut().and_then(Value::as_object_mut)
            && last.get("role").and_then(Value::as_str) == Some("assistant")
            && !last.contains_key("tool_calls")
        {
            last.insert("prefix".into(), Value::Bool(true));
        }

        let mut body = Map::new();
        body.insert(
            "model".into(),
            Value::String(request.model.id().as_str().to_owned()),
        );
        body.insert("messages".into(), Value::Array(messages));
        body.insert("stream".into(), Value::Bool(true));

        if !definitions.is_empty() {
            let tools: Vec<Value> = definitions
                .iter()
                .map(|t: &ToolDefinition| {
                    json!({
                        "type": "function",
                        "function": {
                            "name": t.name,
                            "description": t.description,
                            "parameters": t.input_schema,
                            "strict": false,
                        }
                    })
                })
                .collect();
            body.insert("tools".into(), Value::Array(tools));
        }

        if let Some(choice) = &request.tool_choice {
            let tc = match choice {
                ToolChoice::Auto { .. } => Value::String("auto".into()),
                ToolChoice::None => Value::String("none".into()),
                ToolChoice::Required { .. } => Value::String("any".into()),
                ToolChoice::Tool { name, .. } => {
                    json!({ "type": "function", "function": { "name": name } })
                }
            };
            body.insert("tool_choice".into(), tc);
        }
        if let Some(max_tokens) = request.max_tokens {
            body.insert("max_tokens".into(), Value::Number(max_tokens.into()));
        }
        if let Some(seed) = request.seed {
            body.insert("random_seed".into(), Value::Number(seed.into()));
        }
        if let Some(temp) = request.temperature.and_then(json_number_f64) {
            body.insert("temperature".into(), temp);
        }
        if let Some(top_p) = request.top_p.and_then(json_number_f64) {
            body.insert("top_p".into(), top_p);
        }
        if let Some(fp) = request.frequency_penalty.and_then(json_number_f64) {
            body.insert("frequency_penalty".into(), fp);
        }
        if let Some(pp) = request.presence_penalty.and_then(json_number_f64) {
            body.insert("presence_penalty".into(), pp);
        }
        if let Some(stop) = &request.stop {
            body.insert(
                "stop".into(),
                Value::Array(stop.iter().cloned().map(Value::String).collect()),
            );
        }
        if let Some(sp) = request.native.get("safePrompt").and_then(Value::as_bool) {
            body.insert("safe_prompt".into(), Value::Bool(sp));
        }
        if let Some(v) = request
            .native
            .get("documentImageLimit")
            .and_then(Value::as_u64)
        {
            body.insert("document_image_limit".into(), Value::Number(v.into()));
        }
        if let Some(v) = request
            .native
            .get("documentPageLimit")
            .and_then(Value::as_u64)
        {
            body.insert("document_page_limit".into(), Value::Number(v.into()));
        }
        if let Some(v) = request
            .native
            .get("parallelToolCalls")
            .and_then(Value::as_bool)
        {
            body.insert("parallel_tool_calls".into(), Value::Bool(v));
        }
        if let Some(v) = request
            .native
            .get("reasoningEffort")
            .and_then(Value::as_str)
        {
            body.insert("reasoning_effort".into(), Value::String(v.to_owned()));
        }
        if let Some(v) = request.native.get("promptMode").and_then(Value::as_str) {
            body.insert("prompt_mode".into(), Value::String(v.to_owned()));
        }
        // Vertex rejects `prompt_cache_key` strictly on Mistral `:streamRawPredict`.
        Ok(body)
    }

    fn decode_stream(&self, request: &Request, response: ExecutedResponse) -> EventStream {
        let include_raw = request.include_raw;
        let http = HttpContext {
            url: request.model.base_url().unwrap_or_default().to_owned(),
            status: response.status,
            headers: response.headers.clone(),
        };
        let sse = SseStream::new(
            response.body,
            SseOptions {
                include_done: true,
                allowed_events: None,
            },
        );

        struct State {
            http: HttpContext,
            text_started: bool,
            tool_calls: Vec<StreamEvent>,
            usage: Option<Usage>,
            finish: Option<FinishDetails>,
            finished: bool,
        }

        let state = State {
            http,
            text_started: false,
            tool_calls: Vec::new(),
            usage: None,
            finish: None,
            finished: false,
        };

        let stream = futures_util::stream::unfold(
            (sse, state, VecDeque::<StreamEvent>::new(), include_raw),
            |(mut sse, mut st, mut pending, include_raw)| async move {
                loop {
                    if let Some(ev) = pending.pop_front() {
                        return Some((Ok(ev), (sse, st, pending, include_raw)));
                    }
                    if st.finished {
                        return None;
                    }
                    match sse.next().await {
                        Some(Ok(frame)) => {
                            if frame.data == "[DONE]" {
                                st.finished = true;
                                if let Err(err) = finalize_mistral(&mut st, &mut pending) {
                                    return Some((Err(err), (sse, st, pending, include_raw)));
                                }
                                continue;
                            }
                            let val: Value = match serde_json::from_str(&frame.data) {
                                Ok(v) => v,
                                Err(err) => {
                                    st.finished = true;
                                    return Some((
                                        Err(AiError::invalid_output(
                                            "mistral-chat",
                                            format!("Invalid JSON in Vertex Mistral SSE: {err}"),
                                            Some(frame.data),
                                        )),
                                        (sse, st, pending, include_raw),
                                    ));
                                }
                            };
                            if include_raw {
                                pending.push_back(StreamEvent::Raw(RawEvent { data: val.clone() }));
                            }
                            if let Some(err_obj) = val.get("error").and_then(Value::as_object) {
                                st.finished = true;
                                let msg = err_obj
                                    .get("message")
                                    .and_then(Value::as_str)
                                    .unwrap_or("Mistral error")
                                    .to_owned();
                                let status = err_obj
                                    .get("code")
                                    .and_then(Value::as_u64)
                                    .and_then(|n| u16::try_from(n).ok());
                                let err =
                                    AiError::new(classify_provider_failure(ProviderFailureInput {
                                        message: msg,
                                        status,
                                        raw_body: Some(frame.data),
                                        data: Some(val),
                                        http: Some(st.http.clone()),
                                        retry_after_ms: None,
                                        rate_limit: None,
                                    }));
                                return Some((Err(err), (sse, st, pending, include_raw)));
                            }
                            if let Some(u) = val.get("usage").and_then(Value::as_object) {
                                let input = u.get("prompt_tokens").and_then(Value::as_u64);
                                let output = u.get("completion_tokens").and_then(Value::as_u64);
                                let cached = u
                                    .get("num_cached_tokens")
                                    .and_then(Value::as_u64)
                                    .or_else(|| {
                                        u.get("prompt_tokens_details")
                                            .and_then(|d| d.get("cached_tokens"))
                                            .and_then(Value::as_u64)
                                    });
                                let mut native = NativeMetadata::new();
                                native.insert("mistral".into(), u.clone());
                                st.usage = Some(Usage {
                                    context_tokens: None,
                                    input_tokens: input,
                                    output_tokens: output,
                                    non_cached_input_tokens: subtract_tokens(input, cached),
                                    cache_read_input_tokens: cached,
                                    cache_write_input_tokens: None,
                                    reasoning_tokens: None,
                                    total_tokens: total_tokens(
                                        input,
                                        output,
                                        u.get("total_tokens").and_then(Value::as_u64),
                                    ),
                                    web_searches: None,
                                    cost: None,
                                    native: Some(native),
                                    ..Usage::default()
                                });
                            }
                            if let Some(choice) = val
                                .get("choices")
                                .and_then(Value::as_array)
                                .and_then(|a| a.first())
                                .and_then(Value::as_object)
                            {
                                if let Some(delta) = choice.get("delta").and_then(Value::as_object)
                                {
                                    if let Some(text) = delta.get("content").and_then(Value::as_str)
                                        && !text.is_empty()
                                    {
                                        if !st.text_started {
                                            st.text_started = true;
                                            pending.push_back(StreamEvent::TextStart(
                                                TextStartEvent {
                                                    id: "text-0".into(),
                                                    native: None,
                                                },
                                            ));
                                        }
                                        pending.push_back(StreamEvent::TextDelta(TextDeltaEvent {
                                            id: "text-0".into(),
                                            text: text.to_owned(),
                                            native: None,
                                        }));
                                    }
                                    if let Some(tcs) =
                                        delta.get("tool_calls").and_then(Value::as_array)
                                    {
                                        for tc in tcs {
                                            if let Some(obj) = tc.as_object()
                                                && let Some(func) =
                                                    obj.get("function").and_then(Value::as_object)
                                                && let Some(name) =
                                                    func.get("name").and_then(Value::as_str)
                                            {
                                                let id = obj
                                                    .get("id")
                                                    .and_then(Value::as_str)
                                                    .map(normalize_mistral_tool_id)
                                                    .unwrap_or_else(|| "000000000".into());
                                                let input = match func.get("arguments") {
                                                    Some(Value::String(s)) => {
                                                        serde_json::from_str(s)
                                                            .unwrap_or_else(|_| json!({}))
                                                    }
                                                    Some(v) if v.is_object() => v.clone(),
                                                    _ => json!({}),
                                                };
                                                st.tool_calls.push(StreamEvent::ToolCall(
                                                    ToolCallEvent {
                                                        id,
                                                        name: name.to_owned(),
                                                        namespace: None,
                                                        input,
                                                        provider_executed: None,
                                                        native: None,
                                                    },
                                                ));
                                            }
                                        }
                                    }
                                }
                                if let Some(raw_reason) =
                                    choice.get("finish_reason").and_then(Value::as_str)
                                {
                                    let mapped = match raw_reason {
                                        "stop" => FinishReason::Stop,
                                        "length" | "model_length" => FinishReason::Length,
                                        "tool_calls" => FinishReason::ToolCalls,
                                        "content_filter" => FinishReason::ContentFilter,
                                        "error" | "network_error" => {
                                            st.finished = true;
                                            let err = AiError::new(AiErrorReason::Provider {
                                                message: format!(
                                                    "Mistral Chat stopped with {raw_reason}"
                                                ),
                                                body: Some(frame.data.clone()),
                                                http: Some(st.http.clone()),
                                                code: reported_code(
                                                    Some(&frame.data),
                                                    Some(&st.http),
                                                ),
                                                problem: if raw_reason == "network_error" {
                                                    ProviderProblem::Internal
                                                } else {
                                                    ProviderProblem::Unknown
                                                },
                                                retry_after_ms: None,
                                            });
                                            return Some((
                                                Err(err),
                                                (sse, st, pending, include_raw),
                                            ));
                                        }
                                        _ => FinishReason::Unknown,
                                    };
                                    st.finish =
                                        Some(FinishDetails::new(mapped).with_raw(raw_reason));
                                }
                            }
                        }
                        Some(Err(err)) => {
                            st.finished = true;
                            return Some((Err(err), (sse, st, pending, include_raw)));
                        }
                        None => {
                            st.finished = true;
                            if let Err(err) = finalize_mistral(&mut st, &mut pending) {
                                return Some((Err(err), (sse, st, pending, include_raw)));
                            }
                        }
                    }
                }
            },
        );
        return EventStream::new(stream);

        fn finalize_mistral(st: &mut State, pending: &mut VecDeque<StreamEvent>) -> Result<()> {
            let Some(mut finish) = st.finish.take() else {
                return Err(AiError::new(AiErrorReason::Provider {
                    message: "Mistral Chat stream ended without finish_reason".into(),
                    body: None,
                    http: Some(st.http.clone()),
                    code: None,
                    problem: ProviderProblem::IncompleteStream,
                    retry_after_ms: None,
                }));
            };
            if st.text_started {
                st.text_started = false;
                pending.push_back(StreamEvent::TextEnd(TextEndEvent {
                    id: "text-0".into(),
                    text: None,
                    native: None,
                }));
            }
            let has_tools = !st.tool_calls.is_empty();
            for tc in st.tool_calls.drain(..) {
                pending.push_back(tc);
            }
            if finish.reason == FinishReason::Stop && has_tools {
                finish.reason = FinishReason::ToolCalls;
            }
            pending.push_back(StreamEvent::Finish(FinishEvent {
                finish,
                usage: st.usage.take(),
                message: None,
                native: None,
            }));
            Ok(())
        }
    }
}
