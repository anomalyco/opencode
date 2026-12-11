//! MiniMax provider (`minimax::provider()`).
//!
//! Port of `packages/ai/src/providers/minimax.ts`.

use std::sync::Arc;

use serde_json::{Map, Value};

use crate::api::{Api, LanguageProtocol};
use crate::error::{AiError, Result};
use crate::protocols::regional_shared::{parse_opt_bool, parse_opt_obj, parse_opt_str};
use crate::protocols::{anthropic_messages, open_responses, openai_chat};
use crate::provider::{AuthSource, Provider};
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
pub use crate::schema::provider_options::MiniMaxChatOptions;

const CHAT_NATIVE_KEYS: &[&str] = &[
    // Inherited OpenAI Chat keys
    "store",
    "metadata",
    "safetyIdentifier",
    "streamOptions",
    "topLogprobs",
    "reasoningEffort",
    "reasoningSummary",
    "include",
    "textVerbosity",
    "serviceTier",
    "truncation",
    "allowedTools",
    "maxToolCalls",
    "parallelToolCalls",
    "contextManagement",
    "reasoningMode",
    "reasoningContext",
    // MiniMax Chat keys
    "thinking",
    "reasoningSplit",
];

struct ParsedMiniMaxChatOptions<'a> {
    thinking_type: Option<&'a str>,
    reasoning_split: bool,
}

impl<'a> ParsedMiniMaxChatOptions<'a> {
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
        let opts = ParsedMiniMaxChatOptions::parse(&request.native)?;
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

define_provider_handle! {
    /// Typed MiniMax provider handle serving Messages (default), Chat Completions, Responses,
    /// images, and videos.
    pub struct MiniMax;
}
impl_provider_default_from_env!(MiniMax);
impl_provider_language!(MiniMax);
impl_provider_named_api!(
    MiniMax,
    messages,
    crate::api::ApiKind::Language,
    "messages",
    "Build a MiniMax Messages model."
);
impl_provider_named_api!(
    MiniMax,
    chat,
    crate::api::ApiKind::Language,
    "chat-completions",
    "Build a MiniMax Chat Completions model."
);
impl_provider_named_api!(
    MiniMax,
    responses,
    crate::api::ApiKind::Language,
    "responses",
    "Build a MiniMax Open Responses model."
);
impl_provider_image!(MiniMax);
impl_provider_video!(MiniMax);

impl MiniMax {
    /// Build the MiniMax provider reading `MINIMAX_API_KEY` lazily on each request.
    pub fn from_env() -> Self {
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
        Self::from_provider(pb.build_builtin())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::protocols::openai_chat;

    #[test]
    fn chat_native_keys_match_openai_chat_without_stale_keys() {
        for key in openai_chat::NATIVE_KEYS {
            assert!(
                CHAT_NATIVE_KEYS.contains(key),
                "minimax::CHAT_NATIVE_KEYS missing openai_chat key `{key}`"
            );
        }
        assert!(!CHAT_NATIVE_KEYS.contains(&"previousResponseId"));
        assert!(!CHAT_NATIVE_KEYS.contains(&"promptCacheRetention"));
    }
}
