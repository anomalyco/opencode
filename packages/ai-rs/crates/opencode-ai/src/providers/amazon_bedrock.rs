//! Amazon Bedrock provider: Converse (`bedrock-runtime`) and Mantle (`bedrock-mantle`).
//!
//! Port of `packages/ai/src/providers/amazon-bedrock.ts` and `amazon-bedrock/mantle/*`.

use std::collections::BTreeMap;
use std::sync::Arc;

use serde_json::{Map, Value};

use crate::api::{Api, CompiledRequest, LanguageProtocol};
use crate::auth::aws_sigv4::{bedrock_auth, resolve_bearer_token, resolve_region};
use crate::client::RunOptions;
use crate::error::{AiError, AiErrorReason, Result};
use crate::protocols::anthropic_messages::{self, AnthropicMessagesProtocol, claude_version};
use crate::protocols::bedrock_converse;
use crate::protocols::openai_chat;
use crate::protocols::shared::{openai_default_options, openai_responses_default_options};
use crate::provider::{AuthSource, Provider};
use crate::schema::events::EventStream;
use crate::schema::options::{
    ExplicitCacheCapability, HttpOptions, NativeMap, TimeoutOptions, deep_merge_json,
};
use crate::schema::request::TextRequest;
use crate::secret::Secret;
use crate::transport::{BoxFuture, ExecutedResponse, RequestExecutor};

/// Mantle's Anthropic Messages protocol wrapper: rejects mid-conversation `output_config`
/// effort updates on Opus 5.0 (support on Mantle starts at 5.1+).
struct MantleMessagesProtocol;

impl LanguageProtocol for MantleMessagesProtocol {
    fn base(&self) -> Option<&dyn LanguageProtocol> {
        Some(&AnthropicMessagesProtocol)
    }

    fn id(&self) -> &'static str {
        AnthropicMessagesProtocol.id()
    }

    fn path(&self) -> &'static str {
        anthropic_messages::PATH
    }

    fn supports_effort_updates(&self, request: &TextRequest) -> bool {
        if !AnthropicMessagesProtocol.supports_effort_updates(request) {
            return false;
        }
        if request
            .model
            .capabilities()
            .effective_reasoning_updates()
            .is_some()
        {
            return true;
        }
        claude_version(request.model.id())
            .is_some_and(|v| v.major > 5 || (v.major == 5 && v.minor >= 1))
    }

    fn encode_request(&self, request: &TextRequest) -> Result<Map<String, Value>> {
        AnthropicMessagesProtocol.encode_request(request)
    }

    fn decode_stream(&self, request: &TextRequest, response: ExecutedResponse) -> EventStream {
        AnthropicMessagesProtocol.decode_stream(request, response)
    }

    fn execute_stream<'a>(
        &'a self,
        request: &'a TextRequest,
        compiled: CompiledRequest,
        executor: &'a RequestExecutor,
        timeouts: TimeoutOptions,
        options: &'a RunOptions,
    ) -> BoxFuture<'a, Result<EventStream>> {
        AnthropicMessagesProtocol.execute_stream(request, compiled, executor, timeouts, options)
    }
}

fn mantle_messages_api() -> Api {
    Api::language("messages", Arc::new(MantleMessagesProtocol)).with(|o| {
        o.capabilities.explicit_cache = Some(ExplicitCacheCapability::All);
    })
}

pub use crate::auth::aws_sigv4::{
    AwsAuthMode, AwsCredentialProvider, AwsCredentialSource, AwsCredentials,
};
pub use crate::protocols::bedrock_converse::{
    BedrockConverseOptions, BedrockGuardrail, BedrockOutputFormat, BedrockThinking,
};

define_provider_handle! {
    @without_api_key
    /// Typed Amazon Bedrock provider handle serving Converse (default) and Mantle
    /// (`responses`, `chat-completions`, `messages`).
    pub struct AmazonBedrock;
}
impl_provider_default_from_env!(AmazonBedrock);
impl_provider_language!(AmazonBedrock);
impl_provider_named_api!(
    AmazonBedrock,
    converse,
    crate::api::ApiKind::Language,
    "converse",
    "Build an Amazon Bedrock Converse model."
);
impl_provider_named_api!(
    AmazonBedrock,
    responses,
    crate::api::ApiKind::Language,
    "responses",
    "Build an Amazon Bedrock Mantle Responses model."
);
impl_provider_named_api!(
    AmazonBedrock,
    chat,
    crate::api::ApiKind::Language,
    "chat-completions",
    "Build an Amazon Bedrock Mantle Chat Completions model."
);
impl_provider_named_api!(
    AmazonBedrock,
    messages,
    crate::api::ApiKind::Language,
    "messages",
    "Build an Amazon Bedrock Mantle Anthropic Messages model."
);

impl AmazonBedrock {
    /// Start building an Amazon Bedrock provider with explicit region, credentials, or auth mode.
    pub fn builder() -> AmazonBedrockBuilder {
        AmazonBedrockBuilder::default()
    }

    /// Build an Amazon Bedrock provider using ambient AWS settings (`AWS_REGION`,
    /// `AWS_BEARER_TOKEN_BEDROCK`, or the AWS default credential chain).
    pub fn from_env() -> Self {
        Self::from_provider(Self::builder().assemble())
    }

    /// Return a modified copy with an explicit Bedrock bearer API key.
    ///
    /// Preserves an explicit empty key so requests fail with [`AiErrorReason::Authentication`]
    /// instead of falling back to `AWS_BEARER_TOKEN_BEDROCK`, SigV4, or an earlier configured key.
    pub fn api_key(mut self, key: impl Into<Secret>) -> Self {
        self.inner = self.inner.set_api_key(key.into());
        self
    }
}

/// Hand-written builder for the Amazon Bedrock provider (Converse + Mantle).
#[derive(Default)]
pub struct AmazonBedrockBuilder {
    auth: AmazonBedrockAuth,
    base_url: Option<String>,
    profile: Option<String>,
    region: Option<String>,
    top_p: Option<f64>,
    headers: BTreeMap<String, String>,
    http: HttpOptions,
    native_defaults: NativeMap,
}

/// Credential configuration of an `AmazonBedrockBuilder`.
enum AmazonBedrockAuth {
    /// Resolve a bearer key or sign with SigV4 from the builder's credential options.
    Credential {
        api_key: Option<Secret>,
        mode: Option<AwsAuthMode>,
        credentials: Option<AwsCredentialSource>,
    },
    /// `.no_auth()`: send no credential and leave `authorization` to the caller's headers.
    NoAuth,
    /// Contradictory auth options were set; `build` rejects this state.
    Invalid(&'static str),
}

impl Default for AmazonBedrockAuth {
    fn default() -> Self {
        Self::Credential {
            api_key: None,
            mode: None,
            credentials: None,
        }
    }
}

impl AmazonBedrockBuilder {
    /// Set a Bedrock bearer API key (takes precedence over SigV4 unless `auth_mode(AwsAuthMode::SigV4)`).
    pub fn api_key(mut self, key: impl Into<Secret>) -> Self {
        let secret = key.into();
        self.auth = match self.auth {
            AmazonBedrockAuth::Credential {
                mode, credentials, ..
            } => AmazonBedrockAuth::Credential {
                api_key: Some(secret),
                mode,
                credentials,
            },
            AmazonBedrockAuth::NoAuth => {
                AmazonBedrockAuth::Invalid("Amazon Bedrock no_auth cannot be combined with api_key")
            }
            AmazonBedrockAuth::Invalid(message) => AmazonBedrockAuth::Invalid(message),
        };
        self
    }

    /// Send no credential: no bearer token and no SigV4 signature, leaving `authorization` to the
    /// caller's headers (for example a gateway's bearer token). Cannot be combined with
    /// [`Self::api_key`], [`Self::auth_mode`], or [`Self::credentials`].
    pub fn no_auth(mut self) -> Self {
        self.auth = match self.auth {
            AmazonBedrockAuth::Credential {
                api_key: None,
                mode: None,
                credentials: None,
            }
            | AmazonBedrockAuth::NoAuth => AmazonBedrockAuth::NoAuth,
            AmazonBedrockAuth::Invalid(message) => AmazonBedrockAuth::Invalid(message),
            AmazonBedrockAuth::Credential { .. } => AmazonBedrockAuth::Invalid(
                "Amazon Bedrock no_auth cannot be combined with api_key, auth_mode, or credentials",
            ),
        };
        self
    }

    /// Select auth mode (`Auto`, `Bearer`, or `SigV4`).
    pub fn auth_mode(mut self, mode: AwsAuthMode) -> Self {
        self.auth = match self.auth {
            AmazonBedrockAuth::Credential {
                api_key,
                credentials,
                ..
            } => AmazonBedrockAuth::Credential {
                api_key,
                mode: Some(mode),
                credentials,
            },
            AmazonBedrockAuth::NoAuth => AmazonBedrockAuth::Invalid(
                "Amazon Bedrock no_auth cannot be combined with auth_mode",
            ),
            AmazonBedrockAuth::Invalid(message) => AmazonBedrockAuth::Invalid(message),
        };
        self
    }

    /// Override the computed regional base URL for Converse and Mantle.
    pub fn base_url(mut self, base_url: impl Into<String>) -> Self {
        self.base_url = Some(base_url.into());
        self
    }

    /// Supply static AWS credentials or a dynamic [`AwsCredentialSource`] for SigV4 signing.
    pub fn credentials(mut self, credentials: impl Into<AwsCredentialSource>) -> Self {
        self.auth = match self.auth {
            AmazonBedrockAuth::Credential { api_key, mode, .. } => AmazonBedrockAuth::Credential {
                api_key,
                mode,
                credentials: Some(credentials.into()),
            },
            AmazonBedrockAuth::NoAuth => AmazonBedrockAuth::Invalid(
                "Amazon Bedrock no_auth cannot be combined with credentials",
            ),
            AmazonBedrockAuth::Invalid(message) => AmazonBedrockAuth::Invalid(message),
        };
        self
    }

    /// Select an AWS shared config/credentials profile for the default credential chain.
    pub fn profile(mut self, profile: impl Into<String>) -> Self {
        self.profile = Some(profile.into());
        self
    }

    /// Set the AWS region used for both the endpoint URL and the SigV4 signing scope.
    pub fn region(mut self, region: impl Into<String>) -> Self {
        self.region = Some(region.into());
        self
    }

    /// Set a provider-wide default `top_p` sampling value across Converse and Mantle.
    pub fn top_p(mut self, top_p: f64) -> Self {
        self.top_p = Some(top_p);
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

    /// Set default [`BedrockConverseOptions`] applied to every Converse request on this provider.
    pub fn converse_options(mut self, options: BedrockConverseOptions) -> Self {
        deep_merge_json(&mut self.native_defaults, options.into());
        self
    }

    /// Finalize the Amazon Bedrock [`AmazonBedrock`] provider, validating region and auth mode constraints.
    pub fn build(self) -> Result<AmazonBedrock> {
        match &self.auth {
            AmazonBedrockAuth::Invalid(message) => {
                return Err(AiError::new(
                    AiErrorReason::ProviderConfiguration {
                        provider: "amazon-bedrock".into(),
                    },
                    *message,
                ));
            }
            AmazonBedrockAuth::Credential { api_key, mode, .. } => {
                let mode = mode.unwrap_or_default();
                if mode == AwsAuthMode::SigV4 && api_key.is_some() {
                    return Err(AiError::new(
                        AiErrorReason::ProviderConfiguration {
                            provider: "amazon-bedrock".into(),
                        },
                        "Amazon Bedrock SigV4 auth does not accept apiKey",
                    ));
                }
                if mode == AwsAuthMode::Bearer
                    && resolve_bearer_token(api_key.as_ref(), None, mode).is_none()
                {
                    return Err(AiError::new(
                        AiErrorReason::ProviderConfiguration {
                            provider: "amazon-bedrock".into(),
                        },
                        "Amazon Bedrock bearer auth requires apiKey",
                    ));
                }
            }
            AmazonBedrockAuth::NoAuth => {}
        }

        Ok(AmazonBedrock::from_provider(self.assemble()))
    }

    fn assemble(self) -> Provider {
        // Capture region once when the provider is built so endpoint host and SigV4 scope always match.
        let (region, converse_auth, mantle_auth) = match self.auth {
            AmazonBedrockAuth::Credential {
                api_key,
                mode,
                credentials,
            } => {
                let static_creds = match &credentials {
                    Some(AwsCredentialSource::Static(c)) => Some(c),
                    _ => None,
                };
                let region = resolve_region(self.region.as_deref(), static_creds);
                let cred_source =
                    credentials.unwrap_or_else(|| AwsCredentialSource::DefaultChain {
                        region: region.clone(),
                        profile: self.profile,
                    });
                let mode = mode.unwrap_or_default();
                (
                    region.clone(),
                    bedrock_auth(
                        api_key.clone(),
                        cred_source.clone(),
                        region.clone(),
                        "bedrock",
                        mode,
                    ),
                    bedrock_auth(api_key, cred_source, region, "bedrock-mantle", mode),
                )
            }
            // `build` rejects `Invalid` before assembly, so this keeps assembly total without panicking.
            AmazonBedrockAuth::NoAuth | AmazonBedrockAuth::Invalid(_) => (
                resolve_region(self.region.as_deref(), None),
                AuthSource::None,
                AuthSource::None,
            ),
        };

        let converse_url = self
            .base_url
            .clone()
            .unwrap_or_else(|| format!("https://bedrock-runtime.{region}.amazonaws.com"));
        let mantle_chat_url = self
            .base_url
            .clone()
            .unwrap_or_else(|| format!("https://bedrock-mantle.{region}.api.aws/v1"));
        let mantle_messages_url = self
            .base_url
            .unwrap_or_else(|| format!("https://bedrock-mantle.{region}.api.aws/anthropic/v1"));

        let top_p = self.top_p;

        let mut pb = Provider::builder("amazon-bedrock")
            .http(self.http)
            .native_defaults(self.native_defaults)
            .api(bedrock_converse::api().with(|o| {
                o.base_url = Some(converse_url);
                o.auth = Some(converse_auth);
                o.metadata_key = Some("bedrock".to_owned());
                o.default_top_p = top_p;
            }))
            .api(crate::protocols::open_responses::api().with(|o| {
                o.base_url = Some(mantle_chat_url.clone());
                o.auth = Some(mantle_auth.clone());
                o.metadata_key = Some("mantle".to_owned());
                o.native_defaults_fn = Some(Arc::new(openai_responses_default_options));
                o.default_top_p = top_p;
            }))
            .api(openai_chat::api().with(|o| {
                o.base_url = Some(mantle_chat_url);
                o.auth = Some(mantle_auth.clone());
                o.metadata_key = Some("mantle".to_owned());
                o.native_defaults_fn = Some(Arc::new(openai_default_options));
                o.default_top_p = top_p;
            }))
            .api(mantle_messages_api().with(|o| {
                o.base_url = Some(mantle_messages_url);
                o.auth = Some(mantle_auth);
                o.metadata_key = Some("mantle".to_owned());
                o.default_top_p = top_p;
            }));

        for (k, v) in self.headers {
            pb = pb.header(k, v);
        }

        #[cfg(feature = "catalog")]
        {
            pb = pb.catalog(crate::catalog::amazon_bedrock());
        }
        pb.build_builtin()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::client::compile_request_standalone;
    use crate::schema::request::TextRequest;

    #[test]
    fn no_auth_builds_without_aws_credentials_and_keeps_caller_authorization() {
        assert!(AmazonBedrock::builder().no_auth().build().is_ok());

        let provider = AmazonBedrock::builder()
            .no_auth()
            .region("us-west-2")
            .base_url("http://localhost:8080")
            .header("authorization", "Bearer identity-token")
            .build()
            .expect("no_auth builds without AWS credentials");

        for model in [
            provider.model("anthropic.claude-local"),
            provider.messages("anthropic.claude-local"),
        ] {
            assert!(matches!(model.auth(), AuthSource::None));
            let compiled = compile_request_standalone(&TextRequest::prompt(model, "hi"))
                .expect("compiled request");
            assert_eq!(
                compiled
                    .http_request
                    .headers
                    .get("authorization")
                    .map(String::as_str),
                Some("Bearer identity-token")
            );
            assert!(!compiled.http_request.headers.contains_key("x-amz-date"));
            assert!(
                !compiled
                    .http_request
                    .headers
                    .contains_key("x-amz-security-token")
            );
        }
    }

    #[test]
    fn no_auth_rejects_contradictory_auth_options() {
        fn assert_conflict(builder: AmazonBedrockBuilder) {
            let error = builder
                .build()
                .expect_err("contradictory auth options must fail");
            assert!(matches!(
                error.reason(),
                AiErrorReason::ProviderConfiguration { provider }
                    if provider.as_str() == "amazon-bedrock"
            ));
            assert!(error.message().contains("no_auth"));
        }

        let credentials = || AwsCredentials::new("us-west-2", "AKIA", "secret");
        assert_conflict(AmazonBedrock::builder().no_auth().api_key("key"));
        assert_conflict(AmazonBedrock::builder().api_key("key").no_auth());
        assert_conflict(
            AmazonBedrock::builder()
                .no_auth()
                .auth_mode(AwsAuthMode::Auto),
        );
        assert_conflict(
            AmazonBedrock::builder()
                .auth_mode(AwsAuthMode::SigV4)
                .no_auth(),
        );
        assert_conflict(
            AmazonBedrock::builder()
                .no_auth()
                .auth_mode(AwsAuthMode::Bearer),
        );
        assert_conflict(
            AmazonBedrock::builder()
                .no_auth()
                .credentials(credentials()),
        );
        assert_conflict(
            AmazonBedrock::builder()
                .credentials(credentials())
                .no_auth(),
        );
        assert_conflict(AmazonBedrock::builder().no_auth().api_key(""));
        assert_conflict(AmazonBedrock::builder().api_key("").no_auth());
    }

    #[test]
    fn empty_api_key_fails_authentication_instead_of_falling_back() {
        let creds = AwsCredentials::new("us-east-1", "AKIA", "secret");
        let auto = AmazonBedrock::builder()
            .region("us-east-1")
            .api_key("")
            .credentials(creds)
            .build()
            .expect("empty api_key builds and fails at request time");
        let err = compile_request_standalone(&TextRequest::prompt(auto.model("m"), "hi"))
            .expect_err("empty api_key must fail instead of signing with SigV4");
        assert!(matches!(err.reason(), AiErrorReason::Authentication));

        let bearer = AmazonBedrock::builder()
            .region("us-east-1")
            .auth_mode(AwsAuthMode::Bearer)
            .api_key("")
            .build()
            .expect("empty api_key satisfies bearer presence check at build time");
        let err = compile_request_standalone(&TextRequest::prompt(bearer.model("m"), "hi"))
            .expect_err("empty bearer api_key must fail with Authentication");
        assert!(matches!(err.reason(), AiErrorReason::Authentication));

        let sigv4_err = AmazonBedrock::builder()
            .region("us-east-1")
            .auth_mode(AwsAuthMode::SigV4)
            .api_key("")
            .build()
            .expect_err("SigV4 must reject explicit empty api_key");
        assert!(matches!(
            sigv4_err.reason(),
            AiErrorReason::ProviderConfiguration { .. }
        ));

        let keyed = AmazonBedrock::builder()
            .region("us-east-1")
            .api_key("sk-provider")
            .build()
            .expect("keyed provider builds");
        let err =
            compile_request_standalone(&TextRequest::prompt(keyed.model("m"), "hi").api_key(""))
                .expect_err("empty per-request api_key must not fall back to provider key");
        assert!(matches!(err.reason(), AiErrorReason::Authentication));
    }

    #[test]
    fn post_build_empty_api_key_fails_authentication_instead_of_falling_back() {
        let creds = AwsCredentials::new("us-east-1", "AKIA", "secret");
        let providers = [
            AmazonBedrock::builder()
                .region("us-east-1")
                .build()
                .expect("default provider builds")
                .api_key(""),
            AmazonBedrock::builder()
                .region("us-east-1")
                .credentials(creds)
                .build()
                .expect("credentialed provider builds")
                .api_key(""),
            AmazonBedrock::builder()
                .region("us-east-1")
                .api_key("sk-provider")
                .build()
                .expect("keyed provider builds")
                .api_key(""),
            AmazonBedrock::builder()
                .region("us-east-1")
                .no_auth()
                .build()
                .expect("no_auth provider builds")
                .api_key(""),
        ];

        for provider in &providers {
            for model in [provider.model("m"), provider.messages("m")] {
                let err = compile_request_standalone(&TextRequest::prompt(model, "hi"))
                    .expect_err("post-build empty api_key must fail with Authentication");
                assert!(matches!(err.reason(), AiErrorReason::Authentication));
                assert_eq!(err.message(), "Explicit API key is empty");
            }
        }

        // A non-empty per-request key still overrides the empty handle key.
        let compiled = compile_request_standalone(
            &TextRequest::prompt(providers[2].model("m"), "hi").api_key("sk-req"),
        )
        .expect("per-request key overrides empty handle key");
        assert_eq!(
            compiled
                .http_request
                .headers
                .get("authorization")
                .map(String::as_str),
            Some("Bearer sk-req")
        );
    }
}
