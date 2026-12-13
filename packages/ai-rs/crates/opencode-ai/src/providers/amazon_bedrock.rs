//! Amazon Bedrock provider: Converse (`bedrock-runtime`) and Mantle (`bedrock-mantle`).
//!
//! Port of `packages/ai/src/providers/amazon-bedrock.ts` and `amazon-bedrock/mantle/*`.

use std::borrow::Cow;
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
    ExplicitCacheCapability, HttpOptions, NativeOptions, TimeoutConfig, ToolUpdateKind,
    deep_merge_json,
};
use crate::schema::request::Request;
use crate::secret::Secret;
use crate::transport::{BoxFuture, ExecutedResponse, RequestExecutor};

/// Mantle's Anthropic Messages protocol wrapper: rejects mid-conversation `output_config`
/// effort updates on Opus 5.0 (support on Mantle starts at 5.1+).
struct MantleMessagesProtocol;

impl LanguageProtocol for MantleMessagesProtocol {
    fn id(&self) -> &'static str {
        AnthropicMessagesProtocol.id()
    }

    fn path(&self) -> &'static str {
        anthropic_messages::PATH
    }

    fn path_for(&self, _request: &Request) -> Cow<'static, str> {
        Cow::Borrowed(anthropic_messages::PATH)
    }

    fn fixed_headers(&self) -> &'static [(&'static str, &'static str)] {
        AnthropicMessagesProtocol.fixed_headers()
    }

    fn extra_headers(
        &self,
        request: &Request,
        body: &Map<String, Value>,
        existing_headers: &BTreeMap<String, String>,
    ) -> BTreeMap<String, String> {
        AnthropicMessagesProtocol.extra_headers(request, body, existing_headers)
    }

    fn supports_effort_updates(&self, request: &Request) -> bool {
        if !AnthropicMessagesProtocol.supports_effort_updates(request) {
            return false;
        }
        if request.model.capabilities().reasoning_updates.is_some() {
            return true;
        }
        claude_version(request.model.id())
            .is_some_and(|v| v.major > 5 || (v.major == 5 && v.minor >= 1))
    }

    fn tool_update_kinds(&self) -> &'static [ToolUpdateKind] {
        AnthropicMessagesProtocol.tool_update_kinds()
    }

    fn tool_update_placeable(&self, request: &Request, index: usize) -> bool {
        AnthropicMessagesProtocol.tool_update_placeable(request, index)
    }

    fn encode_request(&self, request: &Request) -> Result<Map<String, Value>> {
        AnthropicMessagesProtocol.encode_request(request)
    }

    fn decode_stream(&self, request: &Request, response: ExecutedResponse) -> EventStream {
        AnthropicMessagesProtocol.decode_stream(request, response)
    }

    fn execute_stream<'a>(
        &'a self,
        request: &'a Request,
        compiled: CompiledRequest,
        executor: &'a RequestExecutor,
        timeouts: TimeoutConfig,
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
}

/// Hand-written builder for the Amazon Bedrock provider (Converse + Mantle).
#[derive(Default)]
pub struct AmazonBedrockBuilder {
    api_key: Option<Secret>,
    no_auth: bool,
    auth_mode: AwsAuthMode,
    base_url: Option<String>,
    credentials: Option<AwsCredentialSource>,
    profile: Option<String>,
    region: Option<String>,
    top_p: Option<f64>,
    headers: BTreeMap<String, String>,
    http: HttpOptions,
    native_defaults: NativeOptions,
}

impl AmazonBedrockBuilder {
    /// Set a Bedrock bearer API key (takes precedence over SigV4 unless `auth_mode(AwsAuthMode::SigV4)`).
    pub fn api_key(mut self, key: impl Into<Secret>) -> Self {
        let secret = key.into();
        if !secret.expose().is_empty() {
            self.api_key = Some(secret);
        }
        self
    }

    /// Send no credential: no bearer token and no SigV4 signature, leaving `authorization` to the
    /// caller's headers (for example a gateway's bearer token).
    pub fn no_auth(mut self) -> Self {
        self.no_auth = true;
        self
    }

    /// Select auth mode (`Auto`, `Bearer`, or `SigV4`).
    pub fn auth_mode(mut self, mode: AwsAuthMode) -> Self {
        self.auth_mode = mode;
        self
    }

    /// Override the computed regional base URL for Converse and Mantle.
    pub fn base_url(mut self, base_url: impl Into<String>) -> Self {
        self.base_url = Some(base_url.into());
        self
    }

    /// Supply static AWS credentials or a dynamic [`AwsCredentialSource`] for SigV4 signing.
    pub fn credentials(mut self, credentials: impl Into<AwsCredentialSource>) -> Self {
        self.credentials = Some(credentials.into());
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
        if self.auth_mode == AwsAuthMode::SigV4 && self.api_key.is_some() {
            return Err(AiError::new(
                AiErrorReason::ProviderConfiguration {
                    provider: "amazon-bedrock".into(),
                },
                "Amazon Bedrock SigV4 auth does not accept apiKey",
            ));
        }
        if self.auth_mode == AwsAuthMode::Bearer
            && !self.no_auth
            && resolve_bearer_token(self.api_key.as_ref(), None, self.auth_mode).is_none()
        {
            return Err(AiError::new(
                AiErrorReason::ProviderConfiguration {
                    provider: "amazon-bedrock".into(),
                },
                "Amazon Bedrock bearer auth requires apiKey",
            ));
        }

        Ok(AmazonBedrock::from_provider(self.assemble()))
    }

    fn assemble(self) -> Provider {
        // Capture region once when the provider is built so endpoint host and SigV4 scope always match.
        let static_creds = match &self.credentials {
            Some(AwsCredentialSource::Static(c)) => Some(c),
            _ => None,
        };
        let region = resolve_region(self.region.as_deref(), static_creds);
        let cred_source = self
            .credentials
            .unwrap_or_else(|| AwsCredentialSource::DefaultChain {
                region: region.clone(),
                profile: self.profile,
            });

        let (converse_auth, mantle_auth) = if self.no_auth {
            (AuthSource::None, AuthSource::None)
        } else {
            (
                bedrock_auth(
                    self.api_key.clone(),
                    cred_source.clone(),
                    region.clone(),
                    "bedrock",
                    self.auth_mode,
                ),
                bedrock_auth(
                    self.api_key,
                    cred_source,
                    region.clone(),
                    "bedrock-mantle",
                    self.auth_mode,
                ),
            )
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

        pb.build_builtin()
    }
}
