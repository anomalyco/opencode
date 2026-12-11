//! Moonshot Open Platform provider (`moonshot::provider()`).
//!
//! Port of `packages/ai/src/providers/moonshot.ts`.

use std::sync::Arc;

use serde_json::{Map, Value};

use crate::api::{Api, LanguageProtocol};
use crate::error::{AiError, Result};
use crate::protocols::regional_shared::{parse_opt_obj, parse_opt_str};
use crate::protocols::{anthropic_messages, open_responses, openai_chat};
use crate::provider::{AuthSource, Model, ModelDefinition, Provider};
use crate::schema::events::EventStream;
use crate::schema::options::{
    Capabilities, Compatibility, ExplicitCacheCapability, MaxTokensField, ToolSchemaSanitizer,
};
use crate::schema::request::Request;
use crate::transport::ExecutedResponse;

pub(crate) const DEFAULT_BASE_URL: &str = "https://api.moonshot.ai/v1";
pub(crate) const DEFAULT_MESSAGES_BASE_URL: &str = "https://api.moonshot.ai/anthropic/v1";

const CHAT_NATIVE_KEYS: &[&str] = &[
    // Inherited OpenAI Chat keys
    "store",
    "reasoningEffort",
    "reasoningSummary",
    "textVerbosity",
    "serviceTier",
    "parallelToolCalls",
    "metadata",
    "safetyIdentifier",
    "include",
    "previousResponseId",
    "promptCacheRetention",
    "contextManagement",
    "reasoningMode",
    "reasoningContext",
    // Moonshot Chat keys
    "thinking",
];

enum KeepOption<'a> {
    Unset,
    Null,
    Value(&'a str),
}

struct MoonshotThinking<'a> {
    kind: &'a str,
    keep: KeepOption<'a>,
}

struct MoonshotChatOptions<'a> {
    thinking: Option<MoonshotThinking<'a>>,
}

impl<'a> MoonshotChatOptions<'a> {
    fn parse(native: &'a Map<String, Value>) -> Result<Self> {
        let _effort = parse_opt_str(native, "reasoningEffort")?;
        let thinking = parse_opt_obj(native, "thinking")?
            .map(|obj| {
                let kind = parse_opt_str(obj, "type")?.ok_or_else(|| {
                    AiError::invalid_request("Invalid option `thinking.type`: expected string")
                })?;
                let keep = match obj.get("keep") {
                    None => KeepOption::Unset,
                    Some(Value::Null) => KeepOption::Null,
                    Some(Value::String(s)) => KeepOption::Value(s.as_str()),
                    Some(other) => {
                        return Err(AiError::invalid_request(format!(
                            "Invalid option `thinking.keep`: expected string or null, got {other}"
                        )));
                    }
                };
                Ok::<_, AiError>(MoonshotThinking { kind, keep })
            })
            .transpose()?;
        Ok(Self { thinking })
    }
}

struct MoonshotChatProtocol;

impl LanguageProtocol for MoonshotChatProtocol {
    fn id(&self) -> &'static str {
        "moonshot-chat"
    }

    fn path(&self) -> &'static str {
        "/chat/completions"
    }

    fn native_keys(&self) -> &'static [&'static str] {
        CHAT_NATIVE_KEYS
    }

    fn encode_request(&self, request: &Request) -> Result<Map<String, Value>> {
        let opts = MoonshotChatOptions::parse(&request.native)?;
        let mut body = openai_chat::encode_request(request)?;
        if let Some(t) = opts.thinking {
            let keep_entry = match t.keep {
                KeepOption::Unset => None,
                KeepOption::Null => Some(("keep".to_owned(), Value::Null)),
                KeepOption::Value(s) => Some(("keep".to_owned(), Value::String(s.to_owned()))),
            };
            let map: Map<String, Value> =
                std::iter::once(("type".to_owned(), Value::String(t.kind.to_owned())))
                    .chain(keep_entry)
                    .collect();
            body.insert("thinking".into(), Value::Object(map));
        }
        Ok(body)
    }

    fn decode_stream(&self, request: &Request, response: ExecutedResponse) -> EventStream {
        openai_chat::decode_stream(request, response)
    }
}

/// Build the Moonshot provider reading `MOONSHOT_API_KEY`, then `MOONSHOTAI_API_KEY`.
///
/// Uses `id = "moonshotai"` and `metadata_key = "moonshot"`.
/// Serves `chat-completions` (default), `messages`, and `responses`.
pub fn provider() -> Provider {
    Provider::builder("moonshotai")
        .metadata_key("moonshot")
        .auth(AuthSource::bearer_env([
            "MOONSHOT_API_KEY",
            "MOONSHOTAI_API_KEY",
        ]))
        .api(
            Api::language("chat-completions", Arc::new(MoonshotChatProtocol)).with(|o| {
                o.base_url = Some(DEFAULT_BASE_URL.to_owned());
                o.compatibility = Compatibility {
                    max_tokens_field: Some(MaxTokensField::MaxTokens),
                    reasoning_field: Some("reasoning_content".into()),
                    sanitizer: Some(ToolSchemaSanitizer::Moonshot),
                    ..Compatibility::default()
                };
                o.capabilities = Capabilities {
                    strict_tools: Some(false),
                    affinity: Some(true),
                    ..Capabilities::default()
                };
            }),
        )
        .api(
            anthropic_messages::api_plain(anthropic_messages::VersionHeader::Omit).with(|o| {
                o.base_url = Some(DEFAULT_MESSAGES_BASE_URL.to_owned());
                o.compatibility = Compatibility {
                    require_signature: Some(false),
                    sanitizer: Some(ToolSchemaSanitizer::Moonshot),
                    ..Compatibility::default()
                };
                o.capabilities = Capabilities {
                    explicit_cache: Some(ExplicitCacheCapability::All),
                    ..Capabilities::default()
                };
            }),
        )
        .api(open_responses::api().with(|o| {
            o.base_url = Some(DEFAULT_BASE_URL.to_owned());
            o.compatibility = Compatibility {
                sanitizer: Some(ToolSchemaSanitizer::Moonshot),
                ..Compatibility::default()
            };
        }))
        .build_builtin()
}

/// Build a Chat Completions model on a Moonshot [`Provider`].
pub fn chat_model(provider: &Provider, model_id: impl Into<crate::schema::ids::ModelId>) -> Model {
    provider.expect_model_for_kind(
        crate::api::ApiKind::Language,
        model_id,
        ModelDefinition::api("chat-completions"),
        "moonshot serves chat-completions",
    )
}

/// Build a Messages model on a Moonshot [`Provider`].
pub fn messages_model(
    provider: &Provider,
    model_id: impl Into<crate::schema::ids::ModelId>,
) -> Model {
    provider.expect_model_for_kind(
        crate::api::ApiKind::Language,
        model_id,
        ModelDefinition::api("messages"),
        "moonshot serves messages",
    )
}

/// Build a Responses model on a Moonshot [`Provider`].
pub fn responses_model(
    provider: &Provider,
    model_id: impl Into<crate::schema::ids::ModelId>,
) -> Model {
    provider.expect_model_for_kind(
        crate::api::ApiKind::Language,
        model_id,
        ModelDefinition::api("responses"),
        "moonshot serves responses",
    )
}
