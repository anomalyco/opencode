//! Built-in AI providers, each behind its own Cargo feature flag and standalone file.
//!
//! Each built-in provider exposes a typed handle (for example `OpenAi`, `Anthropic`,
//! `Google`, `ElevenLabs`) with `from_env()` / `builder()` constructors and **only** the
//! modality and wire-API model selectors that provider actually serves — calling an unsupported
//! modality is a compile-time error rather than a runtime panic.

/// Define a typed built-in provider handle wrapping a [`crate::provider::Provider`].
#[cfg(any_provider)]
macro_rules! define_provider_handle {
    (
        $(#[$meta:meta])*
        pub struct $Name:ident;
    ) => {
        define_provider_handle! {
            @without_base_url
            $(#[$meta])*
            pub struct $Name;
        }

        impl $Name {
            /// Return a modified copy overriding `base_url` across every API served by this provider.
            pub fn base_url(mut self, base_url: impl Into<String>) -> Self {
                self.inner = self.inner.base_url(base_url);
                self
            }
        }
    };
    (
        @without_base_url
        $(#[$meta:meta])*
        pub struct $Name:ident;
    ) => {
        $(#[$meta])*
        #[derive(Debug, Clone)]
        pub struct $Name {
            inner: crate::provider::Provider,
        }

        impl $Name {
            pub(crate) fn from_provider(inner: crate::provider::Provider) -> Self {
                Self { inner }
            }
        }

        impl_provider_handle_methods!($Name);
    };
    (
        @without_api_key
        $(#[$meta:meta])*
        pub struct $Name:ident;
    ) => {
        $(#[$meta])*
        #[derive(Debug, Clone)]
        pub struct $Name {
            inner: crate::provider::Provider,
        }

        impl $Name {
            pub(crate) fn from_provider(inner: crate::provider::Provider) -> Self {
                Self { inner }
            }

            /// Return a modified copy overriding `base_url` across every API served by this provider.
            pub fn base_url(mut self, base_url: impl Into<String>) -> Self {
                self.inner = self.inner.base_url(base_url);
                self
            }
        }

        impl_provider_handle_methods!(@without_api_key $Name);
    };
}

/// Implement the shared forwarding methods and `AsRef`/`From` conversions for a typed provider
/// handle with an `inner: Provider` field (used by `define_provider_handle!` and handles that
/// carry extra routing state).
#[cfg(any_provider)]
macro_rules! impl_provider_handle_methods {
    ($Name:ident) => {
        impl_provider_handle_methods!(@without_api_key $Name);

        impl $Name {
            /// Return a modified copy with an explicit API key (keeping auth header/prefix).
            pub fn api_key(mut self, key: impl Into<crate::secret::Secret>) -> Self {
                self.inner = self.inner.api_key(key);
                self
            }
        }
    };
    (@without_api_key $Name:ident) => {
        impl $Name {
            /// Return ID.
            pub fn id(&self) -> &crate::schema::ids::ProviderId {
                self.inner.id()
            }

            /// All model IDs bundled in this provider's models.dev catalog (empty if none).
            pub fn models(&self) -> Vec<&str> {
                self.inner.models()
            }

            /// Return a modified copy that sends no authentication header.
            pub fn no_auth(mut self) -> Self {
                self.inner = self.inner.no_auth();
                self
            }

            /// Return a modified copy replacing the authentication source.
            pub fn auth(mut self, auth: crate::provider::AuthSource) -> Self {
                self.inner = self.inner.auth(auth);
                self
            }

            /// Return a modified copy with an additional default request header.
            pub fn header(mut self, name: impl Into<String>, value: impl Into<String>) -> Self {
                self.inner = self.inner.header(name, value);
                self
            }

            /// Borrow the underlying dynamic [`crate::provider::Provider`].
            pub fn as_provider(&self) -> &crate::provider::Provider {
                &self.inner
            }

            /// Convert into the underlying dynamic [`crate::provider::Provider`].
            pub fn into_provider(self) -> crate::provider::Provider {
                self.inner
            }
        }

        impl AsRef<crate::provider::Provider> for $Name {
            fn as_ref(&self) -> &crate::provider::Provider {
                &self.inner
            }
        }

        impl From<$Name> for crate::provider::Provider {
            fn from(provider: $Name) -> Self {
                provider.inner
            }
        }
    };
}

/// Implement `Default` delegating to `Self::from_env()`.
#[cfg(any_provider)]
macro_rules! impl_provider_default_from_env {
    ($Name:ident) => {
        impl Default for $Name {
            fn default() -> Self {
                Self::from_env()
            }
        }
    };
}

/// Expose language model constructors (`model`, `model_with`) on a typed provider handle.
#[cfg(any_provider)]
macro_rules! impl_provider_language {
    ($Name:ident) => {
        impl $Name {
            /// Build a language [`crate::provider::Model`] on this provider's default language API.
            pub fn model(
                &self,
                model_id: impl Into<crate::schema::ids::ModelId>,
            ) -> crate::provider::Model {
                self.inner.expect_default_language_model(model_id)
            }

            /// Build a language [`crate::provider::Model`] with explicit API selection and/or overrides.
            pub fn model_with(
                &self,
                model_id: impl Into<crate::schema::ids::ModelId>,
                definition: crate::provider::ModelDefinition,
            ) -> crate::error::Result<crate::provider::Model> {
                self.inner.try_model_with(model_id, definition)
            }
        }
    };
}

/// Expose an infallible named-API model selector on a typed provider handle.
#[cfg(any_provider)]
macro_rules! impl_provider_named_api {
    ($Name:ident, $method:ident, $kind:expr, $api_name:literal, $doc:literal) => {
        impl $Name {
            #[doc = $doc]
            pub fn $method(
                &self,
                model_id: impl Into<crate::schema::ids::ModelId>,
            ) -> crate::provider::Model {
                self.inner.expect_model_for_kind(
                    $kind,
                    model_id,
                    crate::provider::ModelDefinition::api($api_name),
                    concat!(stringify!($Name), " serves ", $api_name),
                )
            }
        }
    };
    ($Name:ident, $method:ident, $kind:expr, $api_name:literal, $doc:literal, cfg = $feature:literal) => {
        impl $Name {
            #[cfg(feature = $feature)]
            #[doc = $doc]
            pub fn $method(
                &self,
                model_id: impl Into<crate::schema::ids::ModelId>,
            ) -> crate::provider::Model {
                self.inner.expect_model_for_kind(
                    $kind,
                    model_id,
                    crate::provider::ModelDefinition::api($api_name),
                    concat!(stringify!($Name), " serves ", $api_name),
                )
            }
        }
    };
}

/// Expose image model constructors on a typed provider handle.
#[cfg(any_provider)]
macro_rules! impl_provider_image {
    ($Name:ident) => {
        impl $Name {
            /// Build an image [`crate::provider::Model`] on this provider's default image API.
            #[cfg(feature = "image")]
            pub fn image(
                &self,
                model_id: impl Into<crate::schema::ids::ModelId>,
            ) -> crate::provider::Model {
                self.inner.expect_default_model_for_kind(
                    crate::api::ApiKind::Image,
                    model_id,
                    concat!(stringify!($Name), " serves an image API"),
                )
            }

            /// Build an image [`crate::provider::Model`] with explicit API selection and/or overrides.
            #[cfg(feature = "image")]
            pub fn image_with(
                &self,
                model_id: impl Into<crate::schema::ids::ModelId>,
                definition: crate::provider::ModelDefinition,
            ) -> crate::error::Result<crate::provider::Model> {
                self.inner.try_image_with(model_id, definition)
            }
        }
    };
}

/// Expose video model constructors on a typed provider handle.
#[cfg(any_provider)]
macro_rules! impl_provider_video {
    ($Name:ident) => {
        impl $Name {
            /// Build a video [`crate::provider::Model`] on this provider's default video API.
            #[cfg(feature = "video")]
            pub fn video(
                &self,
                model_id: impl Into<crate::schema::ids::ModelId>,
            ) -> crate::provider::Model {
                self.inner.expect_default_model_for_kind(
                    crate::api::ApiKind::Video,
                    model_id,
                    concat!(stringify!($Name), " serves a video API"),
                )
            }

            /// Build a video [`crate::provider::Model`] with explicit API selection and/or overrides.
            #[cfg(feature = "video")]
            pub fn video_with(
                &self,
                model_id: impl Into<crate::schema::ids::ModelId>,
                definition: crate::provider::ModelDefinition,
            ) -> crate::error::Result<crate::provider::Model> {
                self.inner.try_video_with(model_id, definition)
            }
        }
    };
}

/// Expose speech model constructors on a typed provider handle.
#[cfg(any_provider)]
macro_rules! impl_provider_speech {
    ($Name:ident) => {
        impl $Name {
            /// Build a speech [`crate::provider::Model`] on this provider's default speech API.
            #[cfg(feature = "speech")]
            pub fn speech(
                &self,
                model_id: impl Into<crate::schema::ids::ModelId>,
            ) -> crate::provider::Model {
                self.inner.expect_default_model_for_kind(
                    crate::api::ApiKind::Speech,
                    model_id,
                    concat!(stringify!($Name), " serves a speech API"),
                )
            }

            /// Build a speech [`crate::provider::Model`] with explicit API selection and/or overrides.
            #[cfg(feature = "speech")]
            pub fn speech_with(
                &self,
                model_id: impl Into<crate::schema::ids::ModelId>,
                definition: crate::provider::ModelDefinition,
            ) -> crate::error::Result<crate::provider::Model> {
                self.inner.try_speech_with(model_id, definition)
            }
        }
    };
}

/// Expose transcription model constructors on a typed provider handle.
#[cfg(any_provider)]
macro_rules! impl_provider_transcription {
    ($Name:ident) => {
        impl $Name {
            /// Build a transcription [`crate::provider::Model`] on this provider's default transcription API.
            #[cfg(feature = "transcription")]
            pub fn transcription(
                &self,
                model_id: impl Into<crate::schema::ids::ModelId>,
            ) -> crate::provider::Model {
                self.inner.expect_default_model_for_kind(
                    crate::api::ApiKind::Transcription,
                    model_id,
                    concat!(stringify!($Name), " serves a transcription API"),
                )
            }

            /// Build a transcription [`crate::provider::Model`] with explicit API selection and/or overrides.
            #[cfg(feature = "transcription")]
            pub fn transcription_with(
                &self,
                model_id: impl Into<crate::schema::ids::ModelId>,
                definition: crate::provider::ModelDefinition,
            ) -> crate::error::Result<crate::provider::Model> {
                self.inner.try_transcription_with(model_id, definition)
            }
        }
    };
}

/// Expose embedding model constructors on a typed provider handle.
#[cfg(any_provider)]
macro_rules! impl_provider_embedding {
    ($Name:ident) => {
        impl $Name {
            /// Build an embedding [`crate::provider::Model`] on this provider's default embedding API.
            #[cfg(feature = "embedding")]
            pub fn embedding(
                &self,
                model_id: impl Into<crate::schema::ids::ModelId>,
            ) -> crate::provider::Model {
                self.inner.expect_default_model_for_kind(
                    crate::api::ApiKind::Embedding,
                    model_id,
                    concat!(stringify!($Name), " serves an embedding API"),
                )
            }

            /// Build an embedding [`crate::provider::Model`] with explicit API selection and/or overrides.
            #[cfg(feature = "embedding")]
            pub fn embedding_with(
                &self,
                model_id: impl Into<crate::schema::ids::ModelId>,
                definition: crate::provider::ModelDefinition,
            ) -> crate::error::Result<crate::provider::Model> {
                self.inner.try_embedding_with(model_id, definition)
            }
        }
    };
}

/// Expose decision model constructors on a typed provider handle.
#[cfg(any_provider)]
macro_rules! impl_provider_decision {
    ($Name:ident) => {
        impl $Name {
            /// Build a decision [`crate::provider::Model`] on this provider's default decision API.
            #[cfg(feature = "decision")]
            pub fn decision(
                &self,
                model_id: impl Into<crate::schema::ids::ModelId>,
            ) -> crate::provider::Model {
                self.inner.expect_default_model_for_kind(
                    crate::api::ApiKind::Decision,
                    model_id,
                    concat!(stringify!($Name), " serves a decision API"),
                )
            }

            /// Build a decision [`crate::provider::Model`] with explicit API selection and/or overrides.
            #[cfg(feature = "decision")]
            pub fn decision_with(
                &self,
                model_id: impl Into<crate::schema::ids::ModelId>,
                definition: crate::provider::ModelDefinition,
            ) -> crate::error::Result<crate::provider::Model> {
                self.inner.try_decision_with(model_id, definition)
            }
        }
    };
}

#[cfg(feature = "alibaba")]
pub mod alibaba;
#[cfg(feature = "amazon-bedrock")]
pub mod amazon_bedrock;
#[cfg(feature = "anthropic")]
pub mod anthropic;
#[cfg(feature = "anthropic-compatible")]
pub mod anthropic_compatible;
#[cfg(feature = "assemblyai")]
pub mod assemblyai;
#[cfg(feature = "azure")]
pub mod azure;
#[cfg(feature = "baseten")]
pub mod baseten;
#[cfg(feature = "byteplus")]
pub mod byteplus;
#[cfg(feature = "cartesia")]
pub mod cartesia;
#[cfg(feature = "cerebras")]
pub mod cerebras;
#[cfg(feature = "cloudflare-ai-gateway")]
pub mod cloudflare_ai_gateway;
#[cfg(any(feature = "cloudflare-ai-gateway", feature = "cloudflare-workers-ai"))]
pub(crate) mod cloudflare_shared;
#[cfg(feature = "cloudflare-workers-ai")]
pub mod cloudflare_workers_ai;
#[cfg(feature = "cohere")]
pub mod cohere;
#[cfg(feature = "deepgram")]
pub mod deepgram;
#[cfg(feature = "deepinfra")]
pub mod deepinfra;
#[cfg(feature = "deepseek")]
pub mod deepseek;
#[cfg(feature = "digitalocean")]
pub mod digitalocean;
#[cfg(feature = "elevenlabs")]
pub mod elevenlabs;
#[cfg(feature = "fireworks")]
pub mod fireworks;
#[cfg(feature = "google")]
pub mod google;
#[cfg(feature = "google-vertex")]
pub mod google_vertex;
#[cfg(feature = "groq")]
pub mod groq;
#[cfg(feature = "meta")]
pub mod meta;
#[cfg(feature = "minimax")]
pub mod minimax;
#[cfg(feature = "mistral")]
pub mod mistral;
#[cfg(feature = "moonshot")]
pub mod moonshot;
#[cfg(feature = "openai")]
pub mod openai;
#[cfg(feature = "openai-compatible")]
pub mod openai_compatible;
#[cfg(feature = "opencode")]
pub mod opencode;
#[cfg(feature = "openrouter")]
pub mod openrouter;
#[cfg(feature = "togetherai")]
pub mod togetherai;
#[cfg(feature = "typesafe-ai")]
pub mod typesafe_ai;
#[cfg(feature = "venice")]
pub mod venice;
#[cfg(feature = "vercel-ai-gateway")]
pub mod vercel_ai_gateway;
#[cfg(feature = "volcengine")]
pub mod volcengine;
#[cfg(feature = "xai")]
pub mod xai;
#[cfg(feature = "zai")]
pub mod zai;
#[cfg(feature = "zai-coding-plan")]
pub mod zai_coding_plan;

#[cfg(feature = "alibaba")]
pub use alibaba::Alibaba;
#[cfg(feature = "amazon-bedrock")]
pub use amazon_bedrock::AmazonBedrock;
#[cfg(feature = "anthropic")]
pub use anthropic::Anthropic;
#[cfg(feature = "anthropic-compatible")]
pub use anthropic_compatible::AnthropicCompatible;
#[cfg(feature = "assemblyai")]
pub use assemblyai::AssemblyAi;
#[cfg(feature = "azure")]
pub use azure::Azure;
#[cfg(feature = "baseten")]
pub use baseten::Baseten;
#[cfg(feature = "byteplus")]
pub use byteplus::BytePlus;
#[cfg(feature = "cartesia")]
pub use cartesia::Cartesia;
#[cfg(feature = "cerebras")]
pub use cerebras::Cerebras;
#[cfg(feature = "cloudflare-ai-gateway")]
pub use cloudflare_ai_gateway::CloudflareAiGateway;
#[cfg(feature = "cloudflare-workers-ai")]
pub use cloudflare_workers_ai::CloudflareWorkersAi;
#[cfg(feature = "cohere")]
pub use cohere::Cohere;
#[cfg(feature = "deepgram")]
pub use deepgram::Deepgram;
#[cfg(feature = "deepinfra")]
pub use deepinfra::DeepInfra;
#[cfg(feature = "deepseek")]
pub use deepseek::DeepSeek;
#[cfg(feature = "digitalocean")]
pub use digitalocean::DigitalOcean;
#[cfg(feature = "elevenlabs")]
pub use elevenlabs::ElevenLabs;
#[cfg(feature = "fireworks")]
pub use fireworks::Fireworks;
#[cfg(feature = "google")]
pub use google::Google;
#[cfg(feature = "google-vertex")]
pub use google_vertex::GoogleVertex;
#[cfg(feature = "groq")]
pub use groq::Groq;
#[cfg(feature = "meta")]
pub use meta::Meta;
#[cfg(feature = "minimax")]
pub use minimax::MiniMax;
#[cfg(feature = "mistral")]
pub use mistral::Mistral;
#[cfg(feature = "moonshot")]
pub use moonshot::Moonshot;
#[cfg(feature = "openai")]
pub use openai::OpenAi;
#[cfg(feature = "openai-compatible")]
pub use openai_compatible::OpenAiCompatible;
#[cfg(feature = "opencode")]
pub use opencode::OpenCode;
#[cfg(feature = "openrouter")]
pub use openrouter::OpenRouter;
#[cfg(feature = "togetherai")]
pub use togetherai::TogetherAi;
#[cfg(feature = "typesafe-ai")]
pub use typesafe_ai::TypesafeAi;
#[cfg(feature = "venice")]
pub use venice::Venice;
#[cfg(feature = "vercel-ai-gateway")]
pub use vercel_ai_gateway::VercelAiGateway;
#[cfg(feature = "volcengine")]
pub use volcengine::Volcengine;
#[cfg(feature = "xai")]
pub use xai::Xai;
#[cfg(feature = "zai")]
pub use zai::Zai;
#[cfg(feature = "zai-coding-plan")]
pub use zai_coding_plan::ZaiCodingPlan;
