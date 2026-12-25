//! `Provider` and `Model` construction.
//!
//! Enforces the core invariant from `@opencode/ai`: models come **only** from providers
//! (`provider.model(id)` / `provider.model_with(id, definition)`). There is no public `Model::new`.

use std::collections::BTreeMap;
use std::fmt;
use std::sync::Arc;

use crate::api::{Api, ApiKind};
use crate::catalog::Catalog;
use crate::error::{AiError, AiErrorReason, Result};
use crate::schema::events::CompactionMechanism;
use crate::schema::ids::{ModelId, ProviderId};
use crate::schema::options::{
    Capabilities, Compatibility, GenerationOptions, HttpOptions, ModelCost, ModelLimits,
    ModelModalities, NativeOptions, deep_merge_json,
};
use crate::secret::Secret;
use crate::transport::{BoxFuture, HttpRequest};

/// Function type for [`CustomAuth`].
pub type CustomAuthFn = Arc<dyn Fn(&mut HttpRequest, Option<&Secret>) -> Result<()> + Send + Sync>;

/// Custom per-request authentication hook (e.g. AWS SigV4 signing or Azure header rewriting).
#[derive(Clone)]
pub struct CustomAuth(pub CustomAuthFn);

impl fmt::Debug for CustomAuth {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("CustomAuth(..)")
    }
}

/// Asynchronous credential resolver for dynamic auth schemes (e.g. Google OAuth/ADC, rotating tokens).
pub trait AuthResolver: Send + Sync {
    /// Resolve auth headers to attach to an outbound HTTP request.
    fn resolve<'a>(
        &'a self,
        provider: &'a str,
        override_key: Option<&'a Secret>,
    ) -> BoxFuture<'a, Result<Vec<(String, String)>>>;

    /// Optional synchronous resolution for offline `compile_request` calls.
    fn resolve_sync(
        &self,
        _provider: &str,
        _override_key: Option<&Secret>,
    ) -> Result<Vec<(String, String)>> {
        Ok(Vec::new())
    }
}

/// How a provider authenticates outbound HTTP requests.
#[derive(Clone)]
pub enum AuthSource {
    /// Read the first non-empty environment variable in `env_vars` when a request is sent.
    Env {
        /// Env vars.
        env_vars: Vec<String>,
        /// Header.
        header: String,
        /// Prefix.
        prefix: Option<String>,
    },
    /// Send a fixed credential supplied by the caller.
    Static {
        /// Secret.
        secret: Secret,
        /// Header.
        header: String,
        /// Prefix.
        prefix: Option<String>,
    },
    /// Custom per-request authenticator run after headers and body are finalized (e.g. SigV4).
    Custom(CustomAuth),
    /// Resolve credentials asynchronously per request (e.g. Google ADC / OAuth2).
    Async(Arc<dyn AuthResolver>),
    /// Send no authentication header (e.g. local Ollama / vLLM).
    None,
}

impl fmt::Debug for AuthSource {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Env {
                env_vars,
                header,
                prefix,
            } => f
                .debug_struct("Env")
                .field("env_vars", env_vars)
                .field("header", header)
                .field("prefix", prefix)
                .finish(),
            Self::Static {
                secret,
                header,
                prefix,
            } => f
                .debug_struct("Static")
                .field("secret", secret)
                .field("header", header)
                .field("prefix", prefix)
                .finish(),
            Self::Custom(_) => f.write_str("Custom(..)"),
            Self::Async(_) => f.write_str("Async(<resolver>)"),
            Self::None => f.write_str("None"),
        }
    }
}

impl AuthSource {
    /// Standard `Authorization: Bearer <key>` loaded lazily from one or more environment variables.
    pub fn bearer_env(env_vars: impl IntoIterator<Item = impl Into<String>>) -> Self {
        Self::Env {
            env_vars: env_vars.into_iter().map(Into::into).collect(),
            header: "authorization".into(),
            prefix: Some("Bearer ".into()),
        }
    }

    /// Standard `Authorization: Bearer <key>` with an explicit credential.
    pub fn bearer(secret: impl Into<Secret>) -> Self {
        Self::Static {
            secret: secret.into(),
            header: "authorization".into(),
            prefix: Some("Bearer ".into()),
        }
    }

    /// Header-based API key (e.g. `x-api-key` or `x-goog-api-key`) with an explicit credential.
    pub fn header(header: impl Into<String>, secret: impl Into<Secret>) -> Self {
        Self::Static {
            secret: secret.into(),
            header: header.into().to_ascii_lowercase(),
            prefix: None,
        }
    }

    /// Header-based API key (e.g. `x-api-key` or `x-goog-api-key`) loaded from env vars.
    pub fn header_env(
        header: impl Into<String>,
        env_vars: impl IntoIterator<Item = impl Into<String>>,
    ) -> Self {
        Self::Env {
            env_vars: env_vars.into_iter().map(Into::into).collect(),
            header: header.into().to_ascii_lowercase(),
            prefix: None,
        }
    }

    /// Dynamic async authentication resolver (e.g. OAuth2 / Google ADC).
    pub fn async_resolver(resolver: Arc<dyn AuthResolver>) -> Self {
        Self::Async(resolver)
    }

    /// Custom header with `Bearer <key>` prefix (e.g. `cf-aig-authorization`) loaded from env vars.
    pub fn header_bearer_env(
        header: impl Into<String>,
        env_vars: impl IntoIterator<Item = impl Into<String>>,
    ) -> Self {
        Self::header_prefix_env(header, "Bearer ", env_vars)
    }

    /// Header-based API key with a custom scheme prefix (e.g. Deepgram `Authorization: Token <key>`).
    pub fn header_prefix_env(
        header: impl Into<String>,
        prefix: impl Into<String>,
        env_vars: impl IntoIterator<Item = impl Into<String>>,
    ) -> Self {
        Self::Env {
            env_vars: env_vars.into_iter().map(Into::into).collect(),
            header: header.into().to_ascii_lowercase(),
            prefix: Some(prefix.into()),
        }
    }

    /// Custom per-request authenticator (e.g. AWS SigV4 signing or Azure header replacement).
    pub fn custom(
        f: impl Fn(&mut HttpRequest, Option<&Secret>) -> Result<()> + Send + Sync + 'static,
    ) -> Self {
        Self::Custom(CustomAuth(Arc::new(f)))
    }

    /// Apply a custom request authenticator after the request headers and body are finalized.
    pub fn apply_custom(
        &self,
        request: &mut HttpRequest,
        override_key: Option<&Secret>,
    ) -> Result<()> {
        if let Self::Custom(auth) = self {
            (auth.0)(request, override_key)?;
        }
        Ok(())
    }

    /// Resolve the `(header_name, header_value)` pair synchronously (for `compile_request`),
    /// honoring any per-request `api_key` override.
    pub fn resolve(
        &self,
        provider: &str,
        override_key: Option<&Secret>,
    ) -> Result<Option<(String, String)>> {
        match self {
            Self::Custom(_) => Ok(None),
            Self::None => match override_key {
                Some(key) => {
                    let raw = validate_explicit_key(provider, key)?;
                    Ok(Some(("authorization".into(), format!("Bearer {raw}"))))
                }
                None => Ok(None),
            },
            Self::Static {
                secret,
                header,
                prefix,
            } => {
                let raw = validate_explicit_key(provider, override_key.unwrap_or(secret))?;
                let value = match prefix {
                    Some(p) => format!("{p}{raw}"),
                    None => raw.to_owned(),
                };
                Ok(Some((header.clone(), value)))
            }
            Self::Env {
                env_vars,
                header,
                prefix,
            } => {
                let raw = if let Some(key) = override_key {
                    validate_explicit_key(provider, key)?.to_owned()
                } else {
                    env_vars
                        .iter()
                        .find_map(|name| std::env::var(name).ok().filter(|v| !v.trim().is_empty()))
                        .ok_or_else(|| {
                            missing_auth_error(
                                provider,
                                format!(
                                    "Missing API key for provider `{provider}` (checked: {})",
                                    env_vars.join(", ")
                                ),
                            )
                        })?
                };
                let value = match prefix {
                    Some(p) => format!("{p}{raw}"),
                    None => raw,
                };
                Ok(Some((header.clone(), value)))
            }
            Self::Async(resolver) => {
                let headers = resolver.resolve_sync(provider, override_key)?;
                Ok(headers.into_iter().next())
            }
        }
    }

    /// Resolve all auth headers asynchronously before dispatching an outbound HTTP request.
    pub fn resolve_async<'a>(
        &'a self,
        provider: &'a str,
        override_key: Option<&'a Secret>,
    ) -> BoxFuture<'a, Result<Vec<(String, String)>>> {
        match self {
            Self::Async(resolver) => resolver.resolve(provider, override_key),
            _ => {
                let res = self.resolve(provider, override_key);
                Box::pin(async move { Ok(res?.into_iter().collect()) })
            }
        }
    }
}

pub(crate) fn validate_explicit_key<'a>(provider: &str, secret: &'a Secret) -> Result<&'a str> {
    if secret.is_placeholder() {
        return Err(missing_auth_error(
            provider,
            "The API key is the \"<redacted>\" placeholder a printed key leaves",
        ));
    }
    let raw = secret.expose();
    if raw.trim().is_empty() {
        return Err(missing_auth_error(provider, "Explicit API key is empty"));
    }
    Ok(raw)
}

fn missing_auth_error(provider: &str, message: impl Into<String>) -> AiError {
    AiError::new(AiErrorReason::Authentication, message.into())
        .with_code(Some(format!("missing_{provider}_api_key")))
}

/// Optional per-model overrides passed to [`Provider::try_model_with`].
#[derive(Debug, Clone, Default)]
pub struct ModelDefinition {
    /// Selected API name override.
    pub api: Option<String>,
    /// Model or route capability flags.
    pub capabilities: Capabilities,
    /// Provider wire-compatibility adjustments.
    /// Protocol compatibility overrides for this model.
    pub compatibility: Compatibility,
    /// HTTP transport overrides (headers, query parameters, timeouts, TLS, raw body overlay).
    /// Default HTTP overrides applied to requests for this model.
    pub http: HttpOptions,
    /// Default portable generation options applied under each language request for this model.
    pub generation: GenerationOptions,
    pub(crate) native_defaults: NativeOptions,
    /// Optional token and context limits from the bundled catalog.
    pub limits: Option<ModelLimits>,
    /// Optional pricing metadata from the bundled catalog.
    pub cost: Option<ModelCost>,
    /// Supported input and output modalities from the bundled catalog.
    pub modalities: Option<ModelModalities>,
}

impl ModelDefinition {
    /// Select a specific API name on the provider.
    pub fn api(api_name: impl Into<String>) -> Self {
        Self {
            api: Some(api_name.into()),
            ..Self::default()
        }
    }

    /// Set capability flags.
    pub fn capabilities(mut self, capabilities: Capabilities) -> Self {
        self.capabilities = capabilities;
        self
    }

    /// Set wire-compatibility flags.
    pub fn compatibility(mut self, compatibility: Compatibility) -> Self {
        self.compatibility = compatibility;
        self
    }

    /// Set HTTP.
    /// Merge default HTTP transport overrides into this model definition.
    pub fn http(mut self, http: HttpOptions) -> Self {
        self.http = self.http.merge(&http);
        self
    }

    /// Merge default portable generation options into this model definition.
    pub fn generation(mut self, generation: GenerationOptions) -> Self {
        self.generation = self.generation.merge(&generation);
        self
    }

    /// Set default typed per-provider options applied to every language request on this model.
    pub fn provider_options(
        mut self,
        options: impl Into<crate::schema::provider_options::ProviderOptions>,
    ) -> Self {
        deep_merge_json(&mut self.native_defaults, options.into().to_wire_map());
        self
    }

    /// Set limits.
    pub fn limits(mut self, limits: ModelLimits) -> Self {
        self.limits = Some(limits);
        self
    }
}

#[derive(Clone)]
struct ModelInner {
    id: ModelId,
    provider: ProviderId,
    api: Api,
    base_url: Option<String>,
    auth: AuthSource,
    metadata_key: String,
    headers: BTreeMap<String, String>,
    query: BTreeMap<String, String>,
    http: HttpOptions,
    capabilities: Capabilities,
    compatibility: Compatibility,
    native_defaults: NativeOptions,
    generation: GenerationOptions,
    limits: Option<ModelLimits>,
    cost: Option<ModelCost>,
    modalities: Option<ModelModalities>,
}

impl fmt::Debug for ModelInner {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ModelInner")
            .field("id", &self.id)
            .field("provider", &self.provider)
            .field("api", &self.api)
            .field(
                "base_url",
                &crate::secret::RedactedOptUrl(self.base_url.as_deref()),
            )
            .field("auth", &self.auth)
            .field("metadata_key", &self.metadata_key)
            .field("headers", &crate::secret::RedactedHeaders(&self.headers))
            .field("query", &crate::secret::RedactedQuery(&self.query))
            .field("http", &self.http)
            .field("capabilities", &self.capabilities)
            .field("compatibility", &self.compatibility)
            .field("native_defaults", &self.native_defaults)
            .field("generation", &self.generation)
            .field("limits", &self.limits)
            .field("cost", &self.cost)
            .field("modalities", &self.modalities)
            .finish()
    }
}

/// Plain model value produced exclusively by a configured provider.
///
/// Cheaply cloneable (backed by an `Arc`) so one model handle can be reused across requests.
#[derive(Debug, Clone)]
pub struct Model(Arc<ModelInner>);

impl Model {
    /// Return ID.
    pub fn id(&self) -> &ModelId {
        &self.0.id
    }

    /// Create the provider provider with default settings.
    pub fn provider(&self) -> &ProviderId {
        &self.0.provider
    }

    /// Return kind.
    pub fn kind(&self) -> ApiKind {
        self.0.api.kind()
    }

    /// Wire API backing this model.
    pub fn api(&self) -> &Api {
        &self.0.api
    }

    /// Return base URL.
    pub fn base_url(&self) -> Option<&str> {
        self.0.base_url.as_deref().or_else(|| self.0.api.base_url())
    }

    /// Return auth.
    pub fn auth(&self) -> &AuthSource {
        &self.0.auth
    }

    /// Return metadata key.
    pub fn metadata_key(&self) -> &str {
        &self.0.metadata_key
    }

    /// Return headers.
    pub fn headers(&self) -> &BTreeMap<String, String> {
        &self.0.headers
    }

    /// Return query.
    pub fn query(&self) -> &BTreeMap<String, String> {
        &self.0.query
    }

    /// Return HTTP.
    pub fn http(&self) -> &HttpOptions {
        &self.0.http
    }

    /// Capability flags for this item.
    pub fn capabilities(&self) -> &Capabilities {
        &self.0.capabilities
    }

    /// Wire-compatibility flags for this item.
    pub fn compatibility(&self) -> &Compatibility {
        &self.0.compatibility
    }

    pub(crate) fn native_defaults(&self) -> &NativeOptions {
        &self.0.native_defaults
    }

    /// Return default portable generation options applied under each language request.
    pub fn generation(&self) -> &GenerationOptions {
        &self.0.generation
    }

    /// Return default top p.
    pub fn default_top_p(&self) -> Option<f64> {
        self.0.generation.top_p
    }

    /// Return limits.
    pub fn limits(&self) -> Option<&ModelLimits> {
        self.0.limits.as_ref()
    }

    /// Return typed pricing metadata from the bundled catalog, when available.
    pub fn cost(&self) -> Option<&ModelCost> {
        self.0.cost.as_ref()
    }

    /// Return modalities.
    pub fn modalities(&self) -> Option<&ModelModalities> {
        self.0.modalities.as_ref()
    }

    /// Whether this model's API supports the requested compaction mechanism.
    pub fn can_compact(&self, mechanism: CompactionMechanism) -> bool {
        self.0.api.supports_compaction(mechanism)
    }

    #[cfg(proto_openai_chat)]
    pub(crate) fn with_capabilities_internal(mut self, capabilities: Capabilities) -> Self {
        Arc::make_mut(&mut self.0).capabilities = capabilities;
        self
    }

    /// Resolve this model's endpoint path, honoring API path overrides over `default_path`.
    #[cfg(any(feature = "embedding", feature = "decision", feature = "experimental"))]
    pub(crate) fn resolve_path(&self, default_path: &str) -> String {
        if let Some(ref f) = self.0.api.overrides.path_fn {
            return f(&self.0.id);
        }
        if let Some(ref path) = self.0.api.overrides.path {
            return path.clone();
        }
        default_path.to_owned()
    }

    /// Resolve any API-level maximum batch size override for this model.
    #[cfg(feature = "embedding")]
    pub(crate) fn max_values(&self) -> Option<usize> {
        self.0
            .api
            .overrides
            .max_values
            .as_ref()
            .and_then(|mv| mv(&self.0.id))
    }
}

type BaseUrlTransform = Arc<dyn Fn(&str) -> String + Send + Sync>;

/// A configured AI provider serving one or more [`Api`]s by [`ApiKind`].
#[derive(Clone)]
pub struct Provider {
    id: ProviderId,
    default_base_url: Option<String>,
    base_url_override: Option<String>,
    base_url_transform: Option<BaseUrlTransform>,
    auth: AuthSource,
    auth_disabled: bool,
    metadata_key: Option<String>,
    apis: BTreeMap<ApiKind, Vec<Api>>,
    catalog: BTreeMap<String, BTreeMap<String, ModelDefinition>>,
    headers: BTreeMap<String, String>,
    query: BTreeMap<String, String>,
    http: HttpOptions,
    capabilities: Capabilities,
    compatibility: Compatibility,
    native_defaults: NativeOptions,
    bundled_catalog: Option<Catalog>,
}

impl fmt::Debug for Provider {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Provider")
            .field("id", &self.id)
            .field(
                "default_base_url",
                &crate::secret::RedactedOptUrl(self.default_base_url.as_deref()),
            )
            .field(
                "base_url_override",
                &crate::secret::RedactedOptUrl(self.base_url_override.as_deref()),
            )
            .field(
                "auth",
                if self.auth_disabled {
                    &AuthSource::None
                } else {
                    &self.auth
                },
            )
            .field("metadata_key", &self.metadata_key)
            .field("apis", &self.apis)
            .field("headers", &crate::secret::RedactedHeaders(&self.headers))
            .field("query", &crate::secret::RedactedQuery(&self.query))
            .finish_non_exhaustive()
    }
}

impl Provider {
    /// Start defining a new provider (`Provider.make` equivalent).
    pub fn builder(id: impl Into<ProviderId>) -> ProviderBuilder {
        ProviderBuilder {
            id: id.into(),
            base_url: None,
            base_url_transform: None,
            auth: AuthSource::None,
            metadata_key: None,
            apis: BTreeMap::new(),
            catalog: BTreeMap::new(),
            headers: BTreeMap::new(),
            query: BTreeMap::new(),
            http: HttpOptions::default(),
            capabilities: Capabilities::default(),
            compatibility: Compatibility::default(),
            native_defaults: NativeOptions::new(),
            bundled_catalog: None,
        }
    }

    /// Return ID.
    pub fn id(&self) -> &ProviderId {
        &self.id
    }

    /// All model IDs bundled in this provider's models.dev catalog (empty if none).
    pub fn models(&self) -> Vec<&str> {
        self.bundled_catalog
            .as_ref()
            .map(Catalog::model_ids)
            .unwrap_or_default()
    }

    /// Return a modified copy of this provider with an explicit API key (keeping auth header/prefix).
    pub fn api_key(mut self, key: impl Into<Secret>) -> Self {
        let secret = key.into();
        if secret.expose().is_empty() {
            return self;
        }
        self.auth_disabled = false;
        self.auth = replace_secret(self.auth, secret.clone());
        for apis in self.apis.values_mut() {
            for api in apis {
                if let Some(auth) = api.overrides.auth.take() {
                    api.overrides.auth = Some(replace_secret(auth, secret.clone()));
                }
            }
        }
        self
    }

    /// Return a modified copy that sends no authentication header unless a request supplies its
    /// own `api_key` (preserving each API's header format for that key or a later `.api_key(...)`).
    pub fn no_auth(self) -> Self {
        self.auth(AuthSource::None)
    }

    /// Return a modified copy replacing the authentication source.
    pub fn auth(mut self, auth: AuthSource) -> Self {
        if matches!(auth, AuthSource::None) {
            // Keep `self.auth` and per-API overrides intact so a later `.api_key(...)` or
            // per-request `Request::api_key(...)` still formats the key with the API's header.
            self.auth_disabled = true;
            return self;
        }
        self.auth_disabled = false;
        self.auth = auth;
        self
    }

    #[cfg(any(
        feature = "cloudflare-ai-gateway",
        all(
            feature = "cloudflare-workers-ai",
            any(feature = "image", feature = "decision")
        )
    ))]
    pub(crate) fn update_api_overrides(
        &mut self,
        kind: ApiKind,
        name: &str,
        f: impl FnOnce(&mut crate::api::ApiOverrides),
    ) {
        if let Some(api) = self
            .apis
            .get_mut(&kind)
            .and_then(|list| list.iter_mut().find(|a| a.name() == name))
        {
            f(&mut api.overrides);
        }
    }

    #[cfg(all(feature = "openai", feature = "image"))]
    pub(crate) fn replace_api(&mut self, api: Api) {
        if let Some(slot) = self
            .apis
            .get_mut(&api.kind())
            .and_then(|list| list.iter_mut().find(|a| a.name() == api.name()))
        {
            *slot = api;
        }
    }

    #[cfg(any(feature = "cloudflare-ai-gateway", feature = "cloudflare-workers-ai"))]
    pub(crate) fn set_default_base_url(&mut self, base_url: Option<String>) {
        self.default_base_url = base_url;
        self.base_url_override = None;
    }

    /// Return a modified copy overriding `base_url` across every API served by this provider.
    pub fn base_url(mut self, base_url: impl Into<String>) -> Self {
        let raw = base_url.into();
        let resolved = match &self.base_url_transform {
            Some(transform) => transform(&raw),
            None => raw,
        };
        self.base_url_override = Some(resolved);
        self
    }

    /// Return a modified copy with an additional default request header.
    pub fn header(mut self, name: impl Into<String>, value: impl Into<String>) -> Self {
        self.headers
            .insert(name.into().to_ascii_lowercase(), value.into());
        self
    }

    /// Return a modified copy with an additional default URL query parameter.
    pub fn query_param(mut self, name: impl Into<String>, value: impl Into<String>) -> Self {
        self.query.insert(name.into(), value.into());
        self
    }

    fn default_language_definition(&self, id: &ModelId) -> ModelDefinition {
        self.bundled_catalog
            .as_ref()
            .and_then(|cat| cat.model_definition(id))
            .map(|mut def| {
                if let Some(ref api_name) = def.api {
                    let has_api = self
                        .apis
                        .get(&ApiKind::Language)
                        .is_some_and(|list| list.iter().any(|a| a.name() == api_name));
                    if !has_api {
                        def.api = None;
                    }
                }
                def
            })
            .unwrap_or_default()
    }

    /// Build a language [`Model`] on this provider's default (first listed) language API,
    /// consulting the provider's bundled models.dev catalog when present.
    pub fn try_model(&self, model_id: impl Into<ModelId>) -> Result<Model> {
        let id = model_id.into();
        let definition = self.default_language_definition(&id);
        self.model_for_kind(ApiKind::Language, id, definition)
    }

    /// Build a language [`Model`] selecting an explicit API name and/or overrides.
    pub fn try_model_with(
        &self,
        model_id: impl Into<ModelId>,
        definition: ModelDefinition,
    ) -> Result<Model> {
        self.model_for_kind(ApiKind::Language, model_id, definition)
    }

    /// Build a speech [`Model`] on this provider's default speech API.
    #[cfg(feature = "speech")]
    pub fn try_speech(&self, model_id: impl Into<ModelId>) -> Result<Model> {
        self.model_for_kind(ApiKind::Speech, model_id, ModelDefinition::default())
    }

    /// Build a speech [`Model`] selecting an explicit API name and/or overrides.
    #[cfg(feature = "speech")]
    pub fn try_speech_with(
        &self,
        model_id: impl Into<ModelId>,
        definition: ModelDefinition,
    ) -> Result<Model> {
        self.model_for_kind(ApiKind::Speech, model_id, definition)
    }

    /// Build a transcription [`Model`] on this provider's default transcription API.
    #[cfg(feature = "transcription")]
    pub fn try_transcription(&self, model_id: impl Into<ModelId>) -> Result<Model> {
        self.model_for_kind(ApiKind::Transcription, model_id, ModelDefinition::default())
    }

    /// Build a transcription [`Model`] selecting an explicit API name and/or overrides.
    #[cfg(feature = "transcription")]
    pub fn try_transcription_with(
        &self,
        model_id: impl Into<ModelId>,
        definition: ModelDefinition,
    ) -> Result<Model> {
        self.model_for_kind(ApiKind::Transcription, model_id, definition)
    }

    /// Build an embedding [`Model`] on this provider's default embedding API.
    #[cfg(feature = "embedding")]
    pub fn try_embedding(&self, model_id: impl Into<ModelId>) -> Result<Model> {
        self.model_for_kind(ApiKind::Embedding, model_id, ModelDefinition::default())
    }

    /// Build an embedding [`Model`] selecting an explicit API name and/or overrides.
    #[cfg(feature = "embedding")]
    pub fn try_embedding_with(
        &self,
        model_id: impl Into<ModelId>,
        definition: ModelDefinition,
    ) -> Result<Model> {
        self.model_for_kind(ApiKind::Embedding, model_id, definition)
    }

    /// Build a decision [`Model`] on this provider's default decision API.
    #[cfg(feature = "decision")]
    pub fn try_decision(&self, model_id: impl Into<ModelId>) -> Result<Model> {
        self.model_for_kind(ApiKind::Decision, model_id, ModelDefinition::default())
    }

    /// Build a decision [`Model`] selecting an explicit API name and/or overrides.
    #[cfg(feature = "decision")]
    pub fn try_decision_with(
        &self,
        model_id: impl Into<ModelId>,
        definition: ModelDefinition,
    ) -> Result<Model> {
        self.model_for_kind(ApiKind::Decision, model_id, definition)
    }

    /// Build an image [`Model`] on this provider's default image API.
    #[cfg(feature = "image")]
    pub fn try_image(&self, model_id: impl Into<ModelId>) -> Result<Model> {
        self.model_for_kind(ApiKind::Image, model_id, ModelDefinition::default())
    }

    /// Build an image [`Model`] selecting an explicit API name and/or overrides.
    #[cfg(feature = "image")]
    pub fn try_image_with(
        &self,
        model_id: impl Into<ModelId>,
        definition: ModelDefinition,
    ) -> Result<Model> {
        self.model_for_kind(ApiKind::Image, model_id, definition)
    }

    /// Build a video [`Model`] on this provider's default video API.
    #[cfg(feature = "video")]
    pub fn try_video(&self, model_id: impl Into<ModelId>) -> Result<Model> {
        self.model_for_kind(ApiKind::Video, model_id, ModelDefinition::default())
    }

    /// Build a video [`Model`] selecting an explicit API name and/or overrides.
    #[cfg(feature = "video")]
    pub fn try_video_with(
        &self,
        model_id: impl Into<ModelId>,
        definition: ModelDefinition,
    ) -> Result<Model> {
        self.model_for_kind(ApiKind::Video, model_id, definition)
    }

    /// Resolve the default language model on a statically-guaranteed typed built-in provider.
    #[cfg(any_provider)]
    pub(crate) fn expect_default_language_model(&self, model_id: impl Into<ModelId>) -> Model {
        self.try_model(model_id)
            .expect("typed built-in provider serves at least one language API")
    }

    /// Resolve a model on a statically-guaranteed modality/API for typed built-in providers.
    ///
    /// Dynamic [`Provider`] callers use fallible `try_*` methods; only typed built-in provider
    /// handles (which only expose modalities/APIs they register) route through this helper.
    #[cfg(any_provider)]
    pub(crate) fn expect_model_for_kind(
        &self,
        kind: ApiKind,
        model_id: impl Into<ModelId>,
        definition: ModelDefinition,
        context: &'static str,
    ) -> Model {
        self.model_for_kind(kind, model_id, definition)
            .expect(context)
    }

    /// Build a [`Model`] for any [`ApiKind`] served by this provider.
    pub(crate) fn model_for_kind(
        &self,
        kind: ApiKind,
        model_id: impl Into<ModelId>,
        definition: ModelDefinition,
    ) -> Result<Model> {
        let model_id: ModelId = model_id.into();

        let list = self
            .apis
            .get(&kind)
            .filter(|l| !l.is_empty())
            .ok_or_else(|| {
                AiError::new(
                    AiErrorReason::ProviderConfiguration {
                        provider: self.id.clone(),
                    },
                    format!("Provider `{}` does not serve any `{kind:?}` API", self.id),
                )
            })?;

        let id: ModelId = model_id;
        let (definition, api) = match definition.api.as_deref() {
            Some(name) => {
                let found = list
                    .iter()
                    .find(|a| a.name() == name)
                    .cloned()
                    .ok_or_else(|| {
                        AiError::new(
                            AiErrorReason::ProviderConfiguration {
                                provider: self.id.clone(),
                            },
                            format!("Provider `{}` does not serve a `{name}` API", self.id),
                        )
                    })?;
                (definition, found)
            }
            None => {
                if let Some((cat_api, cat_def)) = list.iter().find_map(|candidate| {
                    self.catalog
                        .get(candidate.name())
                        .and_then(|models| models.get(id.as_str()))
                        .map(|def| (candidate.clone(), def.clone()))
                }) {
                    let mut native_defaults = cat_def.native_defaults;
                    deep_merge_json(&mut native_defaults, definition.native_defaults);
                    let merged = ModelDefinition {
                        api: Some(cat_api.name().to_owned()),
                        capabilities: merge_capabilities(
                            &cat_def.capabilities,
                            &definition.capabilities,
                        ),
                        compatibility: merge_compatibility(
                            &cat_def.compatibility,
                            &definition.compatibility,
                        ),
                        http: cat_def.http.merge(&definition.http),
                        generation: cat_def.generation.merge(&definition.generation),
                        native_defaults,
                        limits: definition.limits.or(cat_def.limits),
                        cost: definition.cost.or(cat_def.cost),
                        modalities: definition.modalities.or(cat_def.modalities),
                    };
                    (merged, cat_api)
                } else {
                    (definition, list[0].clone())
                }
            }
        };

        let mut headers = self.headers.clone();
        headers.extend(
            api.overrides
                .headers
                .iter()
                .map(|(k, v)| (k.clone(), v.clone())),
        );

        let mut query = self.query.clone();
        query.extend(
            api.overrides
                .query
                .iter()
                .map(|(k, v)| (k.clone(), v.clone())),
        );

        let http = self.http.merge(&api.overrides.http).merge(&definition.http);

        let api_capabilities = match &api.overrides.model_capabilities {
            Some(resolve) => merge_capabilities(&api.overrides.capabilities, &resolve(&id)),
            None => api.overrides.capabilities.clone(),
        };
        let api_compatibility = match &api.overrides.model_compatibility {
            Some(resolve) => merge_compatibility(&api.overrides.compatibility, &resolve(&id)),
            None => api.overrides.compatibility.clone(),
        };

        let capabilities = merge_capabilities(
            &merge_capabilities(&api_capabilities, &self.capabilities),
            &definition.capabilities,
        );
        let compatibility = merge_compatibility(
            &merge_compatibility(&api_compatibility, &self.compatibility),
            &definition.compatibility,
        );

        let mut native_defaults = api.overrides.native_defaults.clone();
        if let Some(resolver) = &api.overrides.native_defaults_fn {
            deep_merge_json(&mut native_defaults, resolver(&id));
        }
        deep_merge_json(&mut native_defaults, self.native_defaults.clone());
        deep_merge_json(&mut native_defaults, definition.native_defaults);

        if let Some(msg) = &api.overrides.config_error {
            return Err(AiError::new(
                AiErrorReason::ProviderConfiguration {
                    provider: self.id.clone(),
                },
                msg.clone(),
            ));
        }
        let base_url = match (&self.base_url_override, &api.overrides.base_url_fn) {
            (Some(explicit), _) => Some(explicit.clone()),
            (None, Some(resolver)) => Some(resolver(&id)?),
            (None, None) => api
                .overrides
                .base_url
                .clone()
                .or_else(|| self.default_base_url.clone()),
        };
        let metadata_key = api
            .overrides
            .metadata_key
            .clone()
            .or_else(|| self.metadata_key.clone())
            .unwrap_or_else(|| self.id.as_str().to_owned());
        let generation = GenerationOptions {
            top_p: api.overrides.default_top_p,
            ..GenerationOptions::default()
        }
        .merge(&definition.generation);

        let auth = if self.auth_disabled {
            override_only_auth(
                self.id.as_str(),
                api.overrides.auth.as_ref().unwrap_or(&self.auth),
            )
        } else {
            match (&api.overrides.auth, &self.auth) {
                (Some(AuthSource::Custom(custom)), AuthSource::Static { secret, .. }) => {
                    let custom = custom.clone();
                    let fallback = secret.clone();
                    AuthSource::custom(move |req, override_key| {
                        (custom.0)(req, override_key.or(Some(&fallback)))
                    })
                }
                (Some(api_auth @ AuthSource::Custom(_)), _) => api_auth.clone(),
                (Some(api_auth), AuthSource::Static { secret, .. }) => match api_auth {
                    AuthSource::Env { header, prefix, .. }
                    | AuthSource::Static { header, prefix, .. } => AuthSource::Static {
                        secret: secret.clone(),
                        header: header.clone(),
                        prefix: prefix.clone(),
                    },
                    AuthSource::Custom(_) | AuthSource::Async(_) => api_auth.clone(),
                    AuthSource::None => AuthSource::None,
                },
                (Some(AuthSource::Env { .. }), AuthSource::None) => AuthSource::None,
                (Some(api_auth), AuthSource::Env { env_vars, .. }) => match api_auth {
                    AuthSource::Env {
                        env_vars: api_env,
                        header,
                        prefix,
                    } => AuthSource::Env {
                        env_vars: if env_vars.is_empty() {
                            api_env.clone()
                        } else {
                            env_vars.clone()
                        },
                        header: header.clone(),
                        prefix: prefix.clone(),
                    },
                    AuthSource::Static { header, prefix, .. } => AuthSource::Env {
                        env_vars: env_vars.clone(),
                        header: header.clone(),
                        prefix: prefix.clone(),
                    },
                    AuthSource::Custom(_) | AuthSource::Async(_) => api_auth.clone(),
                    AuthSource::None => AuthSource::None,
                },
                (Some(api_auth), _) => api_auth.clone(),
                (None, _) => self.auth.clone(),
            }
        };

        Ok(Model(Arc::new(ModelInner {
            id,
            provider: self.id.clone(),
            api,
            base_url,
            auth,
            metadata_key,
            headers,
            query,
            http,
            capabilities,
            compatibility,
            native_defaults,
            generation,
            limits: definition.limits,
            cost: definition.cost,
            modalities: definition.modalities,
        })))
    }
}

/// Hand-written builder for registering a [`Provider`].
pub struct ProviderBuilder {
    id: ProviderId,
    base_url: Option<String>,
    base_url_transform: Option<BaseUrlTransform>,
    auth: AuthSource,
    metadata_key: Option<String>,
    apis: BTreeMap<ApiKind, Vec<Api>>,
    catalog: BTreeMap<String, BTreeMap<String, ModelDefinition>>,
    headers: BTreeMap<String, String>,
    query: BTreeMap<String, String>,
    http: HttpOptions,
    capabilities: Capabilities,
    compatibility: Compatibility,
    native_defaults: NativeOptions,
    bundled_catalog: Option<Catalog>,
}

impl ProviderBuilder {
    /// Set base URL.
    pub fn base_url(mut self, base_url: impl Into<String>) -> Self {
        self.base_url = Some(base_url.into());
        self
    }

    #[cfg(feature = "deepinfra")]
    pub(crate) fn base_url_transform(
        mut self,
        transform: impl Fn(&str) -> String + Send + Sync + 'static,
    ) -> Self {
        self.base_url_transform = Some(Arc::new(transform));
        self
    }

    /// Set auth.
    pub fn auth(mut self, auth: AuthSource) -> Self {
        self.auth = auth;
        self
    }

    /// Set metadata key.
    pub fn metadata_key(mut self, key: impl Into<String>) -> Self {
        self.metadata_key = Some(key.into());
        self
    }

    #[cfg(feature = "catalog")]
    pub(crate) fn catalog(mut self, catalog: Catalog) -> Self {
        self.bundled_catalog = Some(catalog);
        self
    }

    /// Register an [`Api`]. The first API registered for a given [`ApiKind`] is that kind's default.
    pub fn api(mut self, api: Api) -> Self {
        self.apis.entry(api.kind()).or_default().push(api);
        self
    }

    /// Register a catalog default entry mapping `model_id` to `api_name` (and optional defaults).
    pub fn catalog_model(
        mut self,
        api_name: impl Into<String>,
        model_id: impl Into<String>,
        definition: ModelDefinition,
    ) -> Self {
        self.catalog
            .entry(api_name.into())
            .or_default()
            .insert(model_id.into(), definition);
        self
    }

    /// Set header.
    pub fn header(mut self, name: impl Into<String>, value: impl Into<String>) -> Self {
        self.headers
            .insert(name.into().to_ascii_lowercase(), value.into());
        self
    }

    /// Set query param.
    pub fn query_param(mut self, name: impl Into<String>, value: impl Into<String>) -> Self {
        self.query.insert(name.into(), value.into());
        self
    }

    /// Set HTTP.
    pub fn http(mut self, http: HttpOptions) -> Self {
        self.http = self.http.merge(&http);
        self
    }

    /// Set capability flags.
    pub fn capabilities(mut self, capabilities: Capabilities) -> Self {
        self.capabilities = capabilities;
        self
    }

    /// Set wire-compatibility flags.
    pub fn compatibility(mut self, compatibility: Compatibility) -> Self {
        self.compatibility = compatibility;
        self
    }

    #[cfg(any(
        feature = "azure",
        feature = "amazon-bedrock",
        feature = "google-vertex"
    ))]
    pub(crate) fn native_defaults(mut self, defaults: NativeOptions) -> Self {
        deep_merge_json(&mut self.native_defaults, defaults);
        self
    }

    /// Infallible constructor for statically valid built-in provider definitions.
    ///
    /// Debug/test builds verify that no API name is registered twice; user-supplied providers
    /// should use fallible [`Self::build`].
    pub(crate) fn build_builtin(self) -> Provider {
        #[cfg(debug_assertions)]
        {
            let mut seen = std::collections::HashSet::new();
            for apis in self.apis.values() {
                for api in apis {
                    debug_assert!(
                        seen.insert(api.name()),
                        "{} defines duplicate API name \"{}\"",
                        self.id,
                        api.name()
                    );
                }
            }
        }
        Provider {
            id: self.id,
            default_base_url: self.base_url,
            base_url_override: None,
            base_url_transform: self.base_url_transform,
            auth: self.auth,
            auth_disabled: false,
            metadata_key: self.metadata_key,
            apis: self.apis,
            catalog: self.catalog,
            headers: self.headers,
            query: self.query,
            http: self.http,
            capabilities: self.capabilities,
            compatibility: self.compatibility,
            native_defaults: self.native_defaults,
            bundled_catalog: self.bundled_catalog,
        }
    }

    /// Finalize the provider, checking that no API name is registered twice.
    pub fn build(self) -> Result<Provider> {
        let mut seen = std::collections::HashSet::new();
        for apis in self.apis.values() {
            for api in apis {
                if !seen.insert(api.name().to_owned()) {
                    let msg = format!("{} defines duplicate API name \"{}\"", self.id, api.name());
                    return Err(AiError::new(
                        AiErrorReason::ProviderConfiguration { provider: self.id },
                        msg,
                    ));
                }
            }
        }
        Ok(self.build_builtin())
    }
}

fn merge_capabilities(base: &Capabilities, overlay: &Capabilities) -> Capabilities {
    let tools = match (&base.tools, &overlay.tools) {
        (Some(b), Some(o)) => Some(crate::schema::options::ToolCapabilities {
            supported: o.supported.or(b.supported),
            strict: o.strict.or(b.strict),
            choice: o.choice.clone().or_else(|| b.choice.clone()),
            search: o.search.or(b.search),
            freeform: o.freeform.clone().or_else(|| b.freeform.clone()),
            updates: o.updates.clone().or_else(|| b.updates.clone()),
            async_tools: o.async_tools.or(b.async_tools),
        }),
        (None, Some(o)) => Some(o.clone()),
        (Some(b), None) => Some(b.clone()),
        (None, None) => None,
    };
    Capabilities {
        store: overlay.store.or(base.store),
        stream_usage: overlay.stream_usage.or(base.stream_usage),
        structured_output: overlay.structured_output.or(base.structured_output),
        strict_tools: overlay.strict_tools.or(base.strict_tools),
        affinity: overlay.affinity.or(base.affinity),
        explicit_cache: overlay
            .explicit_cache
            .clone()
            .or_else(|| base.explicit_cache.clone()),
        system_updates: overlay.system_updates.or(base.system_updates),
        reasoning_updates: overlay.reasoning_updates.or(base.reasoning_updates),
        reasoning_block_binding: overlay
            .reasoning_block_binding
            .or(base.reasoning_block_binding),
        tool_updates: overlay
            .tool_updates
            .clone()
            .or_else(|| base.tool_updates.clone()),
        message_threads: overlay.message_threads.or(base.message_threads),
        temperature: overlay.temperature.or(base.temperature),
        top_p: overlay.top_p.or(base.top_p),
        top_k: overlay.top_k.or(base.top_k),
        freeform_tools: overlay
            .freeform_tools
            .clone()
            .or_else(|| base.freeform_tools.clone()),
        tools,
        reasoning: overlay.reasoning.clone().or_else(|| base.reasoning.clone()),
        cache: overlay.cache.clone().or_else(|| base.cache.clone()),
        service_tier: overlay
            .service_tier
            .clone()
            .or_else(|| base.service_tier.clone()),
    }
}

fn merge_compatibility(base: &Compatibility, overlay: &Compatibility) -> Compatibility {
    Compatibility {
        max_tokens_field: overlay.max_tokens_field.or(base.max_tokens_field),
        reasoning_field: overlay
            .reasoning_field
            .clone()
            .or_else(|| base.reasoning_field.clone()),
        require_reasoning: overlay.require_reasoning.or(base.require_reasoning),
        require_signature: overlay.require_signature.or(base.require_signature),
        require_finish_reason: overlay.require_finish_reason.or(base.require_finish_reason),
        require_assistant_content: overlay
            .require_assistant_content
            .or(base.require_assistant_content),
        require_assistant_after_tool: overlay
            .require_assistant_after_tool
            .or(base.require_assistant_after_tool),
        zai_tool_stream: overlay.zai_tool_stream.or(base.zai_tool_stream),
        media_input: overlay.media_input.or(base.media_input),
        sanitizer: overlay.sanitizer.or(base.sanitizer),
    }
}

/// Resolves credentials only when a request provides an explicit `override_key`, preserving the
/// underlying API's header format while sending nothing (and reading no env/ADC) otherwise.
struct OverrideOnlyResolver(AuthSource);

impl AuthResolver for OverrideOnlyResolver {
    fn resolve<'a>(
        &'a self,
        provider: &'a str,
        override_key: Option<&'a Secret>,
    ) -> BoxFuture<'a, Result<Vec<(String, String)>>> {
        let Some(key) = override_key else {
            return Box::pin(async { Ok(Vec::new()) });
        };
        if let Err(err) = validate_explicit_key(provider, key) {
            return Box::pin(async move { Err(err) });
        }
        self.0.resolve_async(provider, Some(key))
    }

    fn resolve_sync(
        &self,
        provider: &str,
        override_key: Option<&Secret>,
    ) -> Result<Vec<(String, String)>> {
        let Some(key) = override_key else {
            return Ok(Vec::new());
        };
        validate_explicit_key(provider, key)?;
        Ok(self.0.resolve(provider, Some(key))?.into_iter().collect())
    }
}

fn override_only_auth(provider: &str, auth: &AuthSource) -> AuthSource {
    match auth {
        AuthSource::None => AuthSource::None,
        AuthSource::Env { header, prefix, .. } | AuthSource::Static { header, prefix, .. }
            if header == "authorization" && prefix.as_deref() == Some("Bearer ") =>
        {
            AuthSource::None
        }
        AuthSource::Env { header, prefix, .. } | AuthSource::Static { header, prefix, .. } => {
            AuthSource::async_resolver(Arc::new(OverrideOnlyResolver(AuthSource::Env {
                env_vars: Vec::new(),
                header: header.clone(),
                prefix: prefix.clone(),
            })))
        }
        AuthSource::Async(resolver) => AuthSource::async_resolver(Arc::new(OverrideOnlyResolver(
            AuthSource::Async(resolver.clone()),
        ))),
        AuthSource::Custom(custom) => {
            let custom = custom.clone();
            let provider = provider.to_owned();
            AuthSource::custom(move |req, override_key| {
                let Some(key) = override_key else {
                    return Ok(());
                };
                validate_explicit_key(&provider, key)?;
                (custom.0)(req, Some(key))
            })
        }
    }
}

fn replace_secret(auth: AuthSource, secret: Secret) -> AuthSource {
    match auth {
        AuthSource::Env { header, prefix, .. } | AuthSource::Static { header, prefix, .. } => {
            AuthSource::Static {
                secret,
                header,
                prefix,
            }
        }
        AuthSource::Custom(custom) => AuthSource::custom(move |req, override_key| {
            (custom.0)(req, override_key.or(Some(&secret)))
        }),
        AuthSource::None | AuthSource::Async(_) => AuthSource::bearer(secret),
    }
}
