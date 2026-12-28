//! Venice AI inference provider ([`Venice`], [`VeniceBuilder`]).
//!
//! Serves Venice Chat Completions (`"chat-completions"`) as default and stateless Open Responses
//! (`"responses"`) via `provider.model_with(id, ModelDefinition::api("responses"))`.

use std::collections::BTreeMap;
use std::sync::LazyLock;

use crate::protocols::{open_responses, venice_chat};
use crate::provider::{AuthSource, Provider};
pub use crate::schema::native_options::VeniceOptions;
use crate::secret::Secret;

pub(crate) const DEFAULT_BASE_URL: &str = "https://api.venice.ai/api/v1";

/// Build the Venice provider reading `VENICE_API_KEY` lazily on each request.
static PROVIDER: LazyLock<Provider> =
    LazyLock::new(|| VeniceBuilder::default().build().into_provider());

define_provider_handle! {
    /// Typed Venice AI provider handle serving Venice Chat Completions and Open Responses.
    pub struct Venice;
}
impl_provider_default_from_env!(Venice);
impl_provider_language!(Venice);
impl_provider_named_api!(
    Venice,
    chat,
    crate::api::ApiKind::Language,
    "chat-completions",
    "Build a Venice Chat Completions model."
);
impl_provider_named_api!(
    Venice,
    responses,
    crate::api::ApiKind::Language,
    "responses",
    "Build a Venice stateless Open Responses model."
);

impl Venice {
    /// Build the Venice provider reading `VENICE_API_KEY` lazily on each request.
    pub fn from_env() -> Self {
        Self::from_provider(PROVIDER.clone())
    }

    /// Start configuring a Venice provider (`query_param`, `base_url`, `api_key`, `header`).
    pub fn builder() -> VeniceBuilder {
        VeniceBuilder::default()
    }

    /// Return a modified copy attaching a default URL query parameter to every request.
    ///
    /// Setting an existing key replaces its previous value.
    pub fn query_param(mut self, name: impl Into<String>, value: impl Into<String>) -> Self {
        self.inner = self.inner.query_param(name, value);
        self
    }
}

/// Builder for configuring [`Venice`].
#[derive(Clone, Default)]
pub struct VeniceBuilder {
    base_url: Option<String>,
    api_key: Option<Secret>,
    headers: BTreeMap<String, String>,
    query: BTreeMap<String, String>,
}

impl std::fmt::Debug for VeniceBuilder {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("VeniceBuilder")
            .field(
                "base_url",
                &crate::secret::RedactedOptUrl(self.base_url.as_deref()),
            )
            .field("api_key", &self.api_key)
            .field("headers", &crate::secret::RedactedHeaders(&self.headers))
            .field("query", &crate::secret::RedactedQuery(&self.query))
            .finish()
    }
}

impl VeniceBuilder {
    /// Set base URL.
    pub fn base_url(mut self, base_url: impl Into<String>) -> Self {
        self.base_url = Some(base_url.into());
        self
    }

    /// Set API key. An empty key is ignored so `VENICE_API_KEY` is read instead.
    pub fn api_key(mut self, key: impl Into<Secret>) -> Self {
        let secret = key.into();
        if !secret.expose().is_empty() {
            self.api_key = Some(secret);
        }
        self
    }

    /// Set header.
    pub fn header(mut self, name: impl Into<String>, value: impl Into<String>) -> Self {
        self.headers
            .insert(name.into().to_ascii_lowercase(), value.into());
        self
    }

    /// Set query param. Setting an existing key replaces its previous value.
    pub fn query_param(mut self, name: impl Into<String>, value: impl Into<String>) -> Self {
        self.query.insert(name.into(), value.into());
        self
    }

    /// Build the configured [`Venice`] provider.
    pub fn build(self) -> Venice {
        let auth = match self.api_key {
            Some(key) => AuthSource::bearer(key),
            None => AuthSource::bearer_env(["VENICE_API_KEY"]),
        };
        let mut pb = Provider::builder("venice")
            .base_url(self.base_url.unwrap_or_else(|| DEFAULT_BASE_URL.to_owned()))
            .auth(auth)
            .api(venice_chat::api().with(|o| {
                o.compatibility = venice_chat::default_compatibility();
            }))
            .api(open_responses::api().with(|o| {
                o.native_defaults = open_responses::stateless_responses();
            }));

        for (k, v) in self.headers {
            pb = pb.header(k, v);
        }
        for (k, v) in self.query {
            pb = pb.query_param(k, v);
        }

        #[cfg(feature = "catalog")]
        {
            pb = pb.catalog(crate::catalog::venice());
        }
        Venice::from_provider(pb.build_builtin())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::client::compile_request_standalone;
    use crate::provider::ModelDefinition;
    use crate::schema::options::HttpOptions;
    use crate::schema::request::TextRequest;

    #[test]
    fn query_params_apply_to_chat_and_responses_without_duplicates() {
        let provider = Venice::builder()
            .api_key("fixture")
            .base_url("https://gateway.example/v1")
            .query_param("deployment", "initial")
            .query_param("deployment", "private")
            .query_param("tier", "gold")
            .build();

        let chat =
            compile_request_standalone(&TextRequest::prompt(provider.chat("qwen3-6-27b"), "hi"))
                .unwrap();
        assert_eq!(
            chat.http_request.url,
            "https://gateway.example/v1/chat/completions?deployment=private&tier=gold"
        );

        let responses = compile_request_standalone(&TextRequest::prompt(
            provider.responses("qwen3-6-27b"),
            "hi",
        ))
        .unwrap();
        assert_eq!(
            responses.http_request.url,
            "https://gateway.example/v1/responses?deployment=private&tier=gold"
        );

        // Handle-level, model-level, and request-level query params override cleanly.
        let updated = provider
            .query_param("deployment", "handle")
            .query_param("extra", "1");
        let model = updated
            .model_with(
                "qwen3-6-27b",
                ModelDefinition::default()
                    .http(HttpOptions::default().query_param("tier", "model")),
            )
            .unwrap();
        let req = TextRequest::prompt(model, "hi")
            .http(HttpOptions::default().query_param("deployment", "request"));
        let compiled = compile_request_standalone(&req).unwrap();
        assert_eq!(
            compiled.http_request.url,
            "https://gateway.example/v1/chat/completions?deployment=request&extra=1&tier=model"
        );

        // `from_env()` handle also accepts `query_param` directly.
        let from_env = Venice::from_env()
            .api_key("fixture")
            .base_url("https://gateway.example/v1")
            .query_param("deployment", "private");
        let env_compiled =
            compile_request_standalone(&TextRequest::prompt(from_env.model("qwen3-6-27b"), "hi"))
                .unwrap();
        assert_eq!(
            env_compiled.http_request.url,
            "https://gateway.example/v1/chat/completions?deployment=private"
        );
    }

    #[test]
    fn builder_redacts_debug_and_ignores_empty_api_key() {
        let builder = Venice::builder()
            .base_url("https://gateway.example/v1?api_key=url-secret")
            .api_key("key-secret")
            .header("Authorization", "Bearer hdr-secret")
            .query_param("api_key", "qp-secret")
            .query_param("deployment", "private");
        let rendered = format!("{builder:?}");
        assert!(!rendered.contains("url-secret"));
        assert!(!rendered.contains("key-secret"));
        assert!(!rendered.contains("hdr-secret"));
        assert!(!rendered.contains("qp-secret"));
        assert!(rendered.contains("private"));

        let env_fallback = Venice::builder().api_key("").build();
        assert!(matches!(
            env_fallback.model("qwen3-6-27b").auth(),
            AuthSource::Env { .. }
        ));
    }
}
