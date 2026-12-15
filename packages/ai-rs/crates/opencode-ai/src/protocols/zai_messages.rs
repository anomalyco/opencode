//! Z.AI Coding Plan Anthropic-compatible Messages dialect (`POST /messages`, HTTP/SSE).
//!
//! Port of `packages/ai/src/protocols/zai-messages.ts`.

use std::sync::Arc;

use serde_json::{Map, Value};

use crate::api::{Api, LanguageProtocol};
use crate::error::{AiError, Result};
use crate::protocols::anthropic_messages;
use crate::protocols::regional_shared::{parse_opt_obj, parse_opt_str};
use crate::schema::events::EventStream;
use crate::schema::options::{Capabilities, ExplicitCacheCapability, ToolUpdateKind};
use crate::schema::request::Request;
use crate::transport::ExecutedResponse;

const ADAPTER: &str = "zai-messages";

struct ZaiMessagesOptions<'a> {
    thinking_type: Option<&'a str>,
}

impl<'a> ZaiMessagesOptions<'a> {
    fn parse(native: &'a Map<String, Value>) -> Result<Self> {
        let _effort = parse_opt_str(native, "effort")?;
        let thinking_type = parse_opt_obj(native, "thinking")?
            .map(|obj| {
                parse_opt_str(obj, "type")?.ok_or_else(|| {
                    AiError::invalid_request("Invalid option `thinking.type`: expected string")
                })
            })
            .transpose()?;
        Ok(Self { thinking_type })
    }
}

pub struct ZaiMessagesProtocol;

pub fn api() -> Api {
    Api::language("messages", Arc::new(ZaiMessagesProtocol)).with(|o| {
        o.capabilities = Capabilities {
            explicit_cache: Some(ExplicitCacheCapability::All),
            ..Capabilities::default()
        };
    })
}

impl LanguageProtocol for ZaiMessagesProtocol {
    fn supports_media(&self, mime: &str) -> bool {
        anthropic_messages::AnthropicMessagesProtocol.supports_media(mime)
    }

    fn id(&self) -> &'static str {
        ADAPTER
    }

    fn path(&self) -> &'static str {
        anthropic_messages::PATH
    }

    fn fixed_headers(&self) -> &'static [(&'static str, &'static str)] {
        &[("anthropic-version", "2023-06-01")]
    }

    fn supports_effort_updates(&self, request: &Request) -> bool {
        anthropic_messages::AnthropicMessagesProtocol.supports_effort_updates(request)
    }

    fn tool_update_kinds(&self) -> &'static [ToolUpdateKind] {
        anthropic_messages::AnthropicMessagesProtocol.tool_update_kinds()
    }

    fn tool_update_placeable(&self, request: &Request, index: usize) -> bool {
        anthropic_messages::AnthropicMessagesProtocol.tool_update_placeable(request, index)
    }

    fn encode_request(&self, request: &Request) -> Result<Map<String, Value>> {
        let opts = ZaiMessagesOptions::parse(&request.native)?;

        // Z.AI accepts enabled thinking without Anthropic's mandatory token budget.
        let mut stripped = request.clone();
        stripped.native.remove("thinking");
        let mut body = anthropic_messages::encode_request(&stripped)?;

        if let Some(ty) = opts.thinking_type {
            body.insert(
                "thinking".into(),
                Value::Object(
                    std::iter::once(("type".to_owned(), Value::String(ty.to_owned()))).collect(),
                ),
            );
        }

        Ok(body)
    }

    fn decode_stream(&self, request: &Request, response: ExecutedResponse) -> EventStream {
        anthropic_messages::decode_stream(request, response)
    }
}
