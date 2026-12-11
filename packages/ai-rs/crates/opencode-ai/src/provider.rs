//! `Provider` and `Model` construction.
//!
//! Enforces the core invariant from `@opencode/ai`: models come **only** from providers
//! (`provider.model(id)` / `provider.model_with(id, definition)`). There is no public `Model::new`.

use std::collections::BTreeMap;
use std::fmt;
use std::sync::Arc;

use serde_json::Value;

use crate::api::{Api, ApiKind};
use crate::catalog::Catalog;
use crate::error::{AiError, AiErrorReason, Result};
use crate::schema::events::CompactionMechanism;
use crate::schema::options::{
    Capabilities, Compatibility, HttpOptions, ModelLimits, ModelModalities, NativeOptions,
    deep_merge_json,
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
        env_vars: Vec<String>,
        header: String,
        prefix: Option<String>,
    },
    /// Send a fixed credential supplied by the caller.
    Static {
        secret: Secret,
        header: String,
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
                Some(key) => Ok(Some((
                    "authorization".into(),
                    format!("Bearer {}", key.expose()),
                ))),
                None => Ok(None),
            },
            Self::Static {
                secret,
                header,
                prefix,
            } => {
                let raw = override_key.unwrap_or(secret).expose();
                if raw.trim().is_empty() {
                    return Err(missing_auth_error(provider, "Explicit API key is empty"));
                }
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
                    let v = key.expose();
                    if v.trim().is_empty() {
                        return Err(missing_auth_error(provider, "Explicit API key is empty"));
                    }
                    v.to_owned()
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

fn missing_auth_error(provider: &str, message: impl Into<String>) -> AiError {
    AiError::new(AiErrorReason::Authentication {
        message: message.into(),
        body: None,
        http: None,
        code: Some(format!("missing_{provider}_api_key")),
    })
}

/// Optional per-model overrides passed to [`Provider::model_with`].
#[derive(Debug, Clone, Default)]
pub struct ModelDefinition {
    pub api: Option<String>,
    pub capabilities: Capabilities,
    pub compatibility: Compatibility,
    pub http: HttpOptions,
    pub native_defaults: NativeOptions,
    pub limits: Option<ModelLimits>,
    pub cost: Option<Value>,
    pub modalities: Option<ModelModalities>,
}

impl ModelDefinition {
    pub fn api(api_name: impl Into<String>) -> Self {
        Self {
            api: Some(api_name.into()),
            ..Self::default()
        }
    }

    pub fn capabilities(mut self, capabilities: Capabilities) -> Self {
        self.capabilities = capabilities;
        self
    }

    pub fn compatibility(mut self, compatibility: Compatibility) -> Self {
        self.compatibility = compatibility;
        self
    }

    pub fn http(mut self, http: HttpOptions) -> Self {
        self.http = http;
        self
    }

    pub fn native_defaults(mut self, defaults: NativeOptions) -> Self {
        deep_merge_json(&mut self.native_defaults, defaults);
        self
    }

    pub fn limits(mut self, limits: ModelLimits) -> Self {
        self.limits = Some(limits);
        self
    }
}

/// Plain model value produced exclusively by a configured [`Provider`].
#[derive(Debug, Clone)]
pub struct Model {
    id: String,
    provider: String,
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
    default_top_p: Option<f64>,
    limits: Option<ModelLimits>,
    cost: Option<Value>,
    modalities: Option<ModelModalities>,
}

impl Model {
    pub fn id(&self) -> &str {
        &self.id
    }

    pub fn provider(&self) -> &str {
        &self.provider
    }

    pub fn kind(&self) -> ApiKind {
        self.api.kind()
    }

    pub fn api(&self) -> &Api {
        &self.api
    }

    pub fn base_url(&self) -> Option<&str> {
        self.base_url.as_deref().or_else(|| self.api.base_url())
    }

    pub fn auth(&self) -> &AuthSource {
        &self.auth
    }

    pub fn metadata_key(&self) -> &str {
        &self.metadata_key
    }

    pub fn headers(&self) -> &BTreeMap<String, String> {
        &self.headers
    }

    pub fn query(&self) -> &BTreeMap<String, String> {
        &self.query
    }

    pub fn http(&self) -> &HttpOptions {
        &self.http
    }

    pub fn capabilities(&self) -> &Capabilities {
        &self.capabilities
    }

    pub fn compatibility(&self) -> &Compatibility {
        &self.compatibility
    }

    pub fn native_defaults(&self) -> &NativeOptions {
        &self.native_defaults
    }

    pub fn default_top_p(&self) -> Option<f64> {
        self.default_top_p
    }

    pub fn limits(&self) -> Option<&ModelLimits> {
        self.limits.as_ref()
    }

    pub fn cost(&self) -> Option<&Value> {
        self.cost.as_ref()
    }

    pub fn modalities(&self) -> Option<&ModelModalities> {
        self.modalities.as_ref()
    }

    /// Whether this model's API supports the requested compaction mechanism.
    pub fn can_compact(&self, mechanism: CompactionMechanism) -> bool {
        self.api.supports_compaction(mechanism)
    }

    /// Return a copy of this model with an updated `base_url`.
    pub fn with_base_url(mut self, base_url: impl Into<String>) -> Self {
        self.base_url = Some(base_url.into());
        self
    }

    /// Return a copy of this model with updated `compatibility`.
    pub fn with_compatibility(mut self, compatibility: Compatibility) -> Self {
        self.compatibility = compatibility;
        self
    }

    /// Return a copy of this model with updated `capabilities`.
    pub fn with_capabilities(mut self, capabilities: Capabilities) -> Self {
        self.capabilities = capabilities;
        self
    }

    /// Resolve this model's endpoint path, honoring API path overrides over `default_path`.
    #[cfg(any(feature = "embedding", feature = "decision", feature = "experimental"))]
    pub(crate) fn resolve_path(&self, default_path: &str) -> String {
        if let Some(ref f) = self.api.overrides.path_fn {
            return f(&self.id);
        }
        if let Some(ref path) = self.api.overrides.path {
            return path.clone();
        }
        default_path.to_owned()
    }

    /// Resolve any API-level maximum batch size override for this model.
    #[cfg(feature = "embedding")]
    pub(crate) fn max_values(&self) -> Option<usize> {
        self.api
            .overrides
            .max_values
            .as_ref()
            .and_then(|mv| mv(&self.id))
    }

    /// Return a copy of this model with merged HTTP transport options.
    pub fn with_http(mut self, http: HttpOptions) -> Self {
        self.http = self.http.merge(&http);
        self
    }

    /// Return a copy of this model with merged native defaults.
    pub fn with_native_defaults(mut self, defaults: NativeOptions) -> Self {
        deep_merge_json(&mut self.native_defaults, defaults);
        self
    }
}

/// A configured AI provider serving one or more [`Api`]s by [`ApiKind`].
#[derive(Debug, Clone)]
pub struct Provider {
    id: String,
    default_base_url: Option<String>,
    base_url_override: Option<String>,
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

impl Provider {
    /// Start defining a new provider (`Provider.make` equivalent).
    pub fn builder(id: impl Into<String>) -> ProviderBuilder {
        ProviderBuilder {
            id: id.into(),
            base_url: None,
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

    pub fn id(&self) -> &str {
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

    /// Return a modified copy authenticating with an explicit `Authorization: Bearer <token>`.
    pub fn auth_token(mut self, token: impl Into<Secret>) -> Self {
        self.auth = AuthSource::bearer(token);
        self
    }

    /// Return a modified copy that sends no authentication header.
    pub fn no_auth(mut self) -> Self {
        self.auth = AuthSource::None;
        self
    }

    /// Return a modified copy replacing the authentication source.
    pub fn auth(mut self, auth: AuthSource) -> Self {
        self.auth = auth;
        self
    }

    /// Return a modified copy merging provider-level default `native` options.
    pub fn native_defaults(mut self, defaults: NativeOptions) -> Self {
        deep_merge_json(&mut self.native_defaults, defaults);
        self
    }

    /// Return a modified copy inserting one provider-level default `native` entry.
    pub fn native_default(
        mut self,
        key: impl Into<String>,
        value: impl Into<serde_json::Value>,
    ) -> Self {
        self.native_defaults.insert(key.into(), value.into());
        self
    }

    /// Return a modified copy overriding `base_url` across every API served by this provider.
    pub fn base_url(mut self, base_url: impl Into<String>) -> Self {
        self.base_url_override = Some(base_url.into());
        self
    }

    /// Return a modified copy with an additional default request header.
    pub fn header(mut self, name: impl Into<String>, value: impl Into<String>) -> Self {
        self.headers
            .insert(name.into().to_ascii_lowercase(), value.into());
        self
    }

    /// Return a modified copy merging HTTP transport options.
    pub fn http(mut self, http: HttpOptions) -> Self {
        self.http = self.http.merge(&http);
        self
    }

    /// Return a modified copy setting host-level capabilities.
    pub fn capabilities(mut self, capabilities: Capabilities) -> Self {
        self.capabilities = capabilities;
        self
    }

    /// Return a modified copy setting host-level compatibility flags.
    pub fn compatibility(mut self, compatibility: Compatibility) -> Self {
        self.compatibility = compatibility;
        self
    }

    /// Build a language [`Model`] on this provider's default (first listed) language API,
    /// consulting the provider's bundled models.dev catalog when present.
    pub fn model(&self, model_id: impl Into<String>) -> Model {
        let id = model_id.into();
        let definition = self
            .bundled_catalog
            .as_ref()
            .and_then(|cat| cat.model_definition(&id))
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
            .unwrap_or_default();
        self.expect_model_for_kind(
            ApiKind::Language,
            id,
            definition,
            "language provider serves at least one language API",
        )
    }

    /// Build a language [`Model`] selecting an explicit API name and/or overrides.
    pub fn model_with(
        &self,
        model_id: impl Into<String>,
        definition: ModelDefinition,
    ) -> Result<Model> {
        self.model_for_kind(ApiKind::Language, model_id, definition)
    }

    /// Build a speech [`Model`] on this provider's default speech API.
    #[cfg(feature = "speech")]
    pub fn speech(&self, model_id: impl Into<String>) -> Model {
        self.expect_model_for_kind(
            ApiKind::Speech,
            model_id,
            ModelDefinition::default(),
            "speech provider serves at least one speech API",
        )
    }

    /// Build a speech [`Model`] selecting an explicit API name and/or overrides.
    #[cfg(feature = "speech")]
    pub fn speech_with(
        &self,
        model_id: impl Into<String>,
        definition: ModelDefinition,
    ) -> Result<Model> {
        self.model_for_kind(ApiKind::Speech, model_id, definition)
    }

    /// Build a transcription [`Model`] on this provider's default transcription API.
    #[cfg(feature = "transcription")]
    pub fn transcription(&self, model_id: impl Into<String>) -> Model {
        self.expect_model_for_kind(
            ApiKind::Transcription,
            model_id,
            ModelDefinition::default(),
            "transcription provider serves at least one transcription API",
        )
    }

    /// Build a transcription [`Model`] selecting an explicit API name and/or overrides.
    #[cfg(feature = "transcription")]
    pub fn transcription_with(
        &self,
        model_id: impl Into<String>,
        definition: ModelDefinition,
    ) -> Result<Model> {
        self.model_for_kind(ApiKind::Transcription, model_id, definition)
    }

    /// Build an embedding [`Model`] on this provider's default embedding API.
    pub fn embedding(&self, model_id: impl Into<String>) -> Model {
        self.expect_model_for_kind(
            ApiKind::Embedding,
            model_id,
            ModelDefinition::default(),
            "provider serves at least one embedding API",
        )
    }

    /// Build an embedding [`Model`] selecting an explicit API name and/or overrides.
    pub fn embedding_with(
        &self,
        model_id: impl Into<String>,
        definition: ModelDefinition,
    ) -> Result<Model> {
        self.model_for_kind(ApiKind::Embedding, model_id, definition)
    }

    /// Build a decision [`Model`] on this provider's default decision API.
    pub fn decision(&self, model_id: impl Into<String>) -> Model {
        self.expect_model_for_kind(
            ApiKind::Decision,
            model_id,
            ModelDefinition::default(),
            "provider serves at least one decision API",
        )
    }

    /// Build a decision [`Model`] selecting an explicit API name and/or overrides.
    pub fn decision_with(
        &self,
        model_id: impl Into<String>,
        definition: ModelDefinition,
    ) -> Result<Model> {
        self.model_for_kind(ApiKind::Decision, model_id, definition)
    }

    /// Build an image [`Model`] on this provider's default image API.
    pub fn image(&self, model_id: impl Into<String>) -> Model {
        self.expect_model_for_kind(
            ApiKind::Image,
            model_id,
            ModelDefinition::default(),
            "provider serves a valid image API",
        )
    }

    /// Build an image [`Model`] selecting an explicit API name and/or overrides.
    pub fn image_with(
        &self,
        model_id: impl Into<String>,
        definition: ModelDefinition,
    ) -> Result<Model> {
        self.model_for_kind(ApiKind::Image, model_id, definition)
    }

    /// Build a video [`Model`] on this provider's default video API.
    pub fn video(&self, model_id: impl Into<String>) -> Model {
        self.expect_model_for_kind(
            ApiKind::Video,
            model_id,
            ModelDefinition::default(),
            "provider serves a valid video API",
        )
    }

    /// Resolve a model on a statically-guaranteed modality/API for built-in shorthands.
    ///
    /// Single documented `.expect` exception in `opencode-ai`: `Provider` remains a single
    /// non-generic runtime struct to match `@opencode/ai`, so modality shorthands and built-in
    /// provider API selectors route through this one helper instead of scattering `.expect` calls.
    pub(crate) fn expect_model_for_kind(
        &self,
        kind: ApiKind,
        model_id: impl Into<String>,
        definition: ModelDefinition,
        context: &'static str,
    ) -> Model {
        self.model_for_kind(kind, model_id, definition)
            .expect(context)
    }

    /// Build a video [`Model`] selecting an explicit API name and/or overrides.
    pub fn video_with(
        &self,
        model_id: impl Into<String>,
        definition: ModelDefinition,
    ) -> Result<Model> {
        self.model_for_kind(ApiKind::Video, model_id, definition)
    }

    /// Build a [`Model`] for any [`ApiKind`] served by this provider.
    pub fn model_for_kind(
        &self,
        kind: ApiKind,
        model_id: impl Into<String>,
        definition: ModelDefinition,
    ) -> Result<Model> {
        let model_id: String = model_id.into();

        let list = self
            .apis
            .get(&kind)
            .filter(|l| !l.is_empty())
            .ok_or_else(|| {
                AiError::new(AiErrorReason::ProviderConfiguration {
                    message: format!("Provider `{}` does not serve any `{kind:?}` API", self.id),
                    provider: self.id.clone(),
                })
            })?;

        let id: String = model_id;
        let (definition, api) = match definition.api.as_deref() {
            Some(name) => {
                let found = list
                    .iter()
                    .find(|a| a.name() == name)
                    .cloned()
                    .ok_or_else(|| {
                        AiError::new(AiErrorReason::ProviderConfiguration {
                            message: format!(
                                "Provider `{}` does not serve a `{name}` API",
                                self.id
                            ),
                            provider: self.id.clone(),
                        })
                    })?;
                (definition, found)
            }
            None => {
                if let Some((cat_api, cat_def)) = list.iter().find_map(|candidate| {
                    self.catalog
                        .get(candidate.name())
                        .and_then(|models| models.get(&id))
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
            return Err(AiError::new(AiErrorReason::ProviderConfiguration {
                message: msg.clone(),
                provider: self.id.clone(),
            }));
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
            .unwrap_or_else(|| self.id.clone());
        let default_top_p = api.overrides.default_top_p;

        let auth = match (&api.overrides.auth, &self.auth) {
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
        };

        Ok(Model {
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
            default_top_p,
            limits: definition.limits,
            cost: definition.cost,
            modalities: definition.modalities,
        })
    }
}

/// Hand-written builder for registering a [`Provider`].
pub struct ProviderBuilder {
    id: String,
    base_url: Option<String>,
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
    pub fn base_url(mut self, base_url: impl Into<String>) -> Self {
        self.base_url = Some(base_url.into());
        self
    }

    pub fn auth(mut self, auth: AuthSource) -> Self {
        self.auth = auth;
        self
    }

    pub fn metadata_key(mut self, key: impl Into<String>) -> Self {
        self.metadata_key = Some(key.into());
        self
    }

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

    pub fn header(mut self, name: impl Into<String>, value: impl Into<String>) -> Self {
        self.headers
            .insert(name.into().to_ascii_lowercase(), value.into());
        self
    }

    pub fn query_param(mut self, name: impl Into<String>, value: impl Into<String>) -> Self {
        self.query.insert(name.into(), value.into());
        self
    }

    pub fn http(mut self, http: HttpOptions) -> Self {
        self.http = self.http.merge(&http);
        self
    }

    pub fn capabilities(mut self, capabilities: Capabilities) -> Self {
        self.capabilities = capabilities;
        self
    }

    pub fn compatibility(mut self, compatibility: Compatibility) -> Self {
        self.compatibility = compatibility;
        self
    }

    pub fn native_defaults(mut self, defaults: NativeOptions) -> Self {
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
            auth: self.auth,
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
                    return Err(AiError::new(AiErrorReason::ProviderConfiguration {
                        message: format!(
                            "{} defines duplicate API name \"{}\"",
                            self.id,
                            api.name()
                        ),
                        provider: self.id,
                    }));
                }
            }
        }
        Ok(Provider {
            id: self.id,
            default_base_url: self.base_url,
            base_url_override: None,
            auth: self.auth,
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
        })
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
