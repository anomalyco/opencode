//! Groq inference provider ([`Groq`]).
//!
//! Port of `packages/ai/src/providers/groq.ts`: defaults non-GPT-OSS reasoning models to
//! `reasoning_format: "parsed"`, forwards `include_reasoning` on `openai/gpt-oss-*`,
//! supports `user` and Groq `serviceTier`, and validates option types strictly.

use std::sync::Arc;
use std::sync::LazyLock;

use serde_json::{Map, Value};

use crate::api::{Api, LanguageProtocol};
use crate::error::{AiError, Result};
use crate::protocols::openai_chat::{self, LoweringHooks};
use crate::provider::{AuthSource, Provider};
use crate::schema::events::EventStream;
use crate::schema::options::{Capabilities, Compatibility, MaxTokensField, NativeMap};
use crate::schema::request::TextRequest;
use crate::transport::ExecutedResponse;

pub(crate) const DEFAULT_BASE_URL: &str = "https://api.groq.com/openai/v1";

/// Typed options for Groq Chat Completions requests.
#[derive(Debug, Clone, Default, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[non_exhaustive]
pub struct GroqOptions {
    #[serde(
        rename = "includeReasoning",
        default,
        skip_serializing_if = "Option::is_none"
    )]
    /// Whether to include reasoning tokens in the response.
    pub include_reasoning: Option<bool>,
    /// Reasoning effort level (`"default"`, `"none"`, `"low"`, `"medium"`, `"high"`).
    #[serde(
        rename = "reasoningEffort",
        default,
        skip_serializing_if = "Option::is_none"
    )]
    pub reasoning_effort: Option<String>,
    /// Whether the model may invoke tools in parallel.
    #[serde(
        rename = "parallelToolCalls",
        default,
        skip_serializing_if = "Option::is_none"
    )]
    pub parallel_tool_calls: Option<bool>,
    /// Service tier (`"auto"`, `"flex"`, `"on_demand"`, `"performance"`).
    #[serde(
        rename = "serviceTier",
        default,
        skip_serializing_if = "Option::is_none"
    )]
    pub service_tier: Option<crate::schema::options::ServiceTier>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    /// User.
    pub user: Option<String>,
}

impl GroqOptions {
    /// Set include reasoning.
    pub fn include_reasoning(mut self, value: bool) -> Self {
        self.include_reasoning = Some(value);
        self
    }

    /// Set reasoning effort.
    pub fn reasoning_effort(mut self, effort: impl Into<String>) -> Self {
        self.reasoning_effort = Some(effort.into());
        self
    }

    /// Set parallel tool calls.
    pub fn parallel_tool_calls(mut self, enabled: bool) -> Self {
        self.parallel_tool_calls = Some(enabled);
        self
    }

    /// Set Groq service tier.
    pub fn service_tier(mut self, tier: impl Into<crate::schema::options::ServiceTier>) -> Self {
        self.service_tier = Some(tier.into());
        self
    }

    /// Set user.
    pub fn user(mut self, user: impl Into<String>) -> Self {
        self.user = Some(user.into());
        self
    }
}

impl From<GroqOptions> for NativeMap {
    fn from(opts: GroqOptions) -> Self {
        let mut map = NativeMap::new();
        if let Some(v) = opts.include_reasoning {
            map.insert("includeReasoning".into(), Value::Bool(v));
        }
        if let Some(v) = opts.reasoning_effort {
            map.insert("reasoningEffort".into(), Value::String(v));
        }
        if let Some(v) = opts.parallel_tool_calls {
            map.insert("parallelToolCalls".into(), Value::Bool(v));
        }
        if let Some(v) = opts.service_tier {
            map.insert("serviceTier".into(), Value::String(v.as_str().to_owned()));
        }
        if let Some(v) = opts.user {
            map.insert("user".into(), Value::String(v));
        }
        map
    }
}

struct GroqChatProtocol;

impl LanguageProtocol for GroqChatProtocol {
    fn id(&self) -> &'static str {
        "groq-chat"
    }

    fn media_support(&self) -> Option<crate::MediaSupport> {
        Some(crate::MediaSupport::CHAT)
    }

    fn path(&self) -> &'static str {
        "/chat/completions"
    }

    fn encode_request(&self, request: &TextRequest) -> Result<Map<String, Value>> {
        let include_reasoning = match request.native_raw.get("includeReasoning") {
            None => None,
            Some(v) => Some(v.as_bool().ok_or_else(|| {
                AiError::invalid_request("Groq option `includeReasoning` must be a boolean")
            })?),
        };
        let user = match request.native_raw.get("user") {
            None => None,
            Some(v) => Some(
                v.as_str()
                    .ok_or_else(|| AiError::invalid_request("Groq option `user` must be a string"))?
                    .to_owned(),
            ),
        };

        let mut body = openai_chat::encode_request_with_hooks(request, &LoweringHooks::default())?;
        let id = request.model.id();
        let gpt_oss = id.starts_with("openai/gpt-oss-");
        // Fallback for callers without catalog capabilities (Groq has no bundled catalog).
        let reasoning = request
            .model
            .capabilities()
            .reasoning
            .as_ref()
            .and_then(|r| r.supported)
            .unwrap_or_else(|| {
                !id.starts_with("allam-2-") && !id.starts_with("meta-llama/llama-prompt-guard-")
            });
        if gpt_oss {
            if let Some(inc) = include_reasoning {
                body.insert("include_reasoning".into(), Value::Bool(inc));
            }
        } else if reasoning {
            body.insert("reasoning_format".into(), Value::String("parsed".into()));
        }
        if let Some(u) = user {
            body.insert("user".into(), Value::String(u));
        }
        Ok(body)
    }

    fn decode_stream(&self, request: &TextRequest, response: ExecutedResponse) -> EventStream {
        openai_chat::decode_chat_stream(request, response)
    }
}

/// Build the Groq provider reading `GROQ_API_KEY` lazily on each request.
static PROVIDER: LazyLock<Provider> = LazyLock::new(|| {
    let api = Api::language("chat-completions", Arc::new(GroqChatProtocol)).with(|o| {
        o.compatibility = Compatibility {
            max_tokens_field: Some(MaxTokensField::MaxCompletionTokens),
            reasoning_field: Some("reasoning".into()),
            require_reasoning: Some(false),
            ..Compatibility::default()
        };
        o.capabilities = Capabilities {
            strict_tools: Some(false),
            ..Capabilities::default()
        };
    });
    let pb = Provider::builder("groq")
        .base_url(DEFAULT_BASE_URL)
        .auth(AuthSource::bearer_env(["GROQ_API_KEY"]))
        .api(api);
    #[cfg(feature = "catalog")]
    let pb = pb.catalog(crate::catalog::groq());
    pb.build_builtin()
});

define_provider_handle! {
    /// Typed Groq provider handle serving Chat Completions.
    pub struct Groq;
}
impl_provider_default_from_env!(Groq);
impl_provider_language!(Groq);

impl Groq {
    /// Build the Groq provider reading `GROQ_API_KEY` lazily on each request.
    pub fn from_env() -> Self {
        Self::from_provider(PROVIDER.clone())
    }
}
