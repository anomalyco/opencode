//! MiniMax provider (`minimax::provider()`).
//!
//! Port of `packages/ai/src/providers/minimax.ts`.

use std::sync::Arc;

use serde_json::{Map, Value};

use crate::api::{Api, LanguageProtocol};
use crate::error::{AiError, Result};
use crate::protocols::regional_shared::{parse_opt_bool, parse_opt_obj, parse_opt_str};
use crate::protocols::{anthropic_messages, open_responses, openai_chat};
use crate::provider::{AuthSource, Model, ModelDefinition, Provider};
use crate::schema::events::EventStream;
use crate::schema::options::{Capabilities, Compatibility, ExplicitCacheCapability};
use crate::schema::request::Request;
use crate::transport::ExecutedResponse;

pub(crate) const DEFAULT_BASE_URL: &str = "https://api.minimax.io/v1";
pub(crate) const DEFAULT_MESSAGES_BASE_URL: &str = "https://api.minimax.io/anthropic/v1";

#[cfg(feature = "image")]
pub use crate::protocols::minimax_images::MiniMaxImageOptions;
#[cfg(feature = "video")]
pub use crate::protocols::minimax_video::MiniMaxVideoOptions;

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
    // MiniMax Chat keys
    "thinking",
    "reasoningSplit",
];

struct MiniMaxChatOptions<'a> {
    thinking_type: Option<&'a str>,
    reasoning_split: bool,
}

impl<'a> MiniMaxChatOptions<'a> {
    fn parse(native: &'a Map<String, Value>) -> Result<Self> {
        let thinking_type = parse_opt_obj(native, "thinking")?
            .map(|obj| {
                parse_opt_str(obj, "type")?.ok_or_else(|| {
                    AiError::invalid_request("Invalid option `thinking.type`: expected string")
                })
            })
            .transpose()?;
        // MiniMax otherwise embeds <think> tags in ordinary assistant text.
        let reasoning_split = parse_opt_bool(native, "reasoningSplit")?.unwrap_or(true);
        Ok(Self {
            thinking_type,
            reasoning_split,
        })
    }
}

struct MiniMaxChatProtocol;

impl LanguageProtocol for MiniMaxChatProtocol {
    fn id(&self) -> &'static str {
        "minimax-chat"
    }

    fn path(&self) -> &'static str {
        "/chat/completions"
    }

    fn native_keys(&self) -> &'static [&'static str] {
        CHAT_NATIVE_KEYS
    }

    fn encode_request(&self, request: &Request) -> Result<Map<String, Value>> {
        let opts = MiniMaxChatOptions::parse(&request.native)?;
        let mut body = openai_chat::encode_request(request)?;
        if let Some(ty) = opts.thinking_type {
            body.insert(
                "thinking".into(),
                Value::Object(
                    std::iter::once(("type".to_owned(), Value::String(ty.to_owned()))).collect(),
                ),
            );
        }
        body.insert("reasoning_split".into(), Value::Bool(opts.reasoning_split));
        Ok(body)
    }

    fn decode_stream(&self, request: &Request, response: ExecutedResponse) -> EventStream {
        openai_chat::decode_stream(request, response)
    }
}

/// Build the MiniMax provider reading `MINIMAX_API_KEY` lazily on each request.
///
/// Serves `messages` (default), `chat-completions`, and `responses`.
pub fn provider() -> Provider {
    let mut pb = Provider::builder("minimax")
        .auth(AuthSource::bearer_env(["MINIMAX_API_KEY"]))
        .api(
            anthropic_messages::api_plain(anthropic_messages::VersionHeader::Send).with(|o| {
                o.base_url = Some(DEFAULT_MESSAGES_BASE_URL.to_owned());
                o.compatibility = Compatibility {
                    require_signature: Some(false),
                    ..Compatibility::default()
                };
                o.capabilities = Capabilities {
                    explicit_cache: Some(ExplicitCacheCapability::All),
                    ..Capabilities::default()
                };
            }),
        )
        .api(
            Api::language("chat-completions", Arc::new(MiniMaxChatProtocol)).with(|o| {
                o.base_url = Some(DEFAULT_BASE_URL.to_owned());
                o.capabilities = Capabilities {
                    strict_tools: Some(false),
                    ..Capabilities::default()
                };
            }),
        )
        .api(open_responses::api().with(|o| {
            o.base_url = Some(DEFAULT_BASE_URL.to_owned());
        }));
    #[cfg(feature = "image")]
    {
        pb = pb.api(crate::protocols::minimax_images::api().with(|o| {
            o.base_url = Some(DEFAULT_BASE_URL.to_owned());
        }));
    }
    #[cfg(feature = "video")]
    {
        pb = pb.api(crate::protocols::minimax_video::api().with(|o| {
            o.base_url = Some(crate::protocols::minimax_video::DEFAULT_BASE_URL.to_owned());
        }));
    }
    pb.build_builtin()
}

/// Build a Messages model on a MiniMax [`Provider`].
pub fn messages_model(
    provider: &Provider,
    model_id: impl Into<crate::schema::ids::ModelId>,
) -> Model {
    provider.expect_model_for_kind(
        crate::api::ApiKind::Language,
        model_id,
        ModelDefinition::api("messages"),
        "minimax serves messages",
    )
}

/// Build a Chat Completions model on a MiniMax [`Provider`].
pub fn chat_model(provider: &Provider, model_id: impl Into<crate::schema::ids::ModelId>) -> Model {
    provider.expect_model_for_kind(
        crate::api::ApiKind::Language,
        model_id,
        ModelDefinition::api("chat-completions"),
        "minimax serves chat-completions",
    )
}

/// Build a Responses model on a MiniMax [`Provider`].
pub fn responses_model(
    provider: &Provider,
    model_id: impl Into<crate::schema::ids::ModelId>,
) -> Model {
    provider.expect_model_for_kind(
        crate::api::ApiKind::Language,
        model_id,
        ModelDefinition::api("responses"),
        "minimax serves responses",
    )
}
