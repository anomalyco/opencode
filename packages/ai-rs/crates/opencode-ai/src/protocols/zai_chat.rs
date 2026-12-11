//! Z.AI Chat Completions dialect (`POST /chat/completions`, HTTP/SSE).
//!
//! Port of `packages/ai/src/protocols/zai-chat.ts`.

use std::sync::{Arc, LazyLock};

use regex::Regex;
use serde_json::{Map, Value};

use crate::api::{Api, LanguageProtocol};
use crate::error::{AiError, Result};
use crate::protocols::openai_chat;
use crate::protocols::regional_shared::{parse_opt_bool, parse_opt_obj, parse_opt_str};
use crate::schema::events::EventStream;
use crate::schema::options::{Capabilities, Compatibility, MaxTokensField};
use crate::schema::request::Request;
use crate::transport::ExecutedResponse;

const ADAPTER: &str = "zai-chat";

pub const NATIVE_KEYS: &[&str] = &[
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
    // Z.AI Chat dialect keys
    "thinking",
    "toolStream",
    "doSample",
    "responseFormat",
    "requestID",
    "userID",
];

static GLM_VERSION_RE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"(?i)(?:^|/)glm-(\d+)(?:\.(\d+))?(?:-|$)").expect("valid static GLM version regex")
});

/// Tool streaming was introduced in GLM-4.6; later versions inherit support.
fn supports_tool_streaming(model_id: &str) -> bool {
    let Some(caps) = GLM_VERSION_RE.captures(model_id) else {
        return false;
    };
    let major: u64 = caps
        .get(1)
        .and_then(|m| m.as_str().parse().ok())
        .unwrap_or(0);
    let minor: u64 = caps
        .get(2)
        .and_then(|m| m.as_str().parse().ok())
        .unwrap_or(0);
    major > 4 || (major == 4 && minor >= 6)
}

struct ZaiThinking<'a> {
    kind: Option<&'a str>,
    clear_thinking: Option<bool>,
}

struct ZaiChatOptions<'a> {
    thinking: Option<ZaiThinking<'a>>,
    tool_stream: Option<bool>,
    do_sample: Option<bool>,
    response_format_type: Option<&'a str>,
    request_id: Option<&'a str>,
    user_id: Option<&'a str>,
}

impl<'a> ZaiChatOptions<'a> {
    fn parse(native: &'a Map<String, Value>) -> Result<Self> {
        let _reasoning_effort = parse_opt_str(native, "reasoningEffort")?;
        let thinking = parse_opt_obj(native, "thinking")?
            .map(|obj| {
                Ok::<_, AiError>(ZaiThinking {
                    kind: parse_opt_str(obj, "type")?,
                    clear_thinking: parse_opt_bool(obj, "clear_thinking")?,
                })
            })
            .transpose()?;
        let response_format_type = parse_opt_obj(native, "responseFormat")?
            .map(|obj| {
                parse_opt_str(obj, "type")?.ok_or_else(|| {
                    AiError::invalid_request(
                        "Invalid option `responseFormat.type`: expected string",
                    )
                })
            })
            .transpose()?;

        Ok(Self {
            thinking,
            tool_stream: parse_opt_bool(native, "toolStream")?,
            do_sample: parse_opt_bool(native, "doSample")?,
            response_format_type,
            request_id: parse_opt_str(native, "requestID")?,
            user_id: parse_opt_str(native, "userID")?,
        })
    }
}

pub fn compatibility() -> Compatibility {
    Compatibility {
        max_tokens_field: Some(MaxTokensField::MaxTokens),
        reasoning_field: Some("reasoning_content".into()),
        zai_tool_stream: Some(false),
        ..Compatibility::default()
    }
}

pub fn capabilities() -> Capabilities {
    Capabilities {
        strict_tools: Some(false),
        ..Capabilities::default()
    }
}

pub struct ZaiChatProtocol;

pub fn api() -> Api {
    Api::language("chat-completions", Arc::new(ZaiChatProtocol)).with(|o| {
        o.capabilities = capabilities();
        o.compatibility = compatibility();
    })
}

impl LanguageProtocol for ZaiChatProtocol {
    fn id(&self) -> &'static str {
        ADAPTER
    }

    fn path(&self) -> &'static str {
        "/chat/completions"
    }

    fn native_keys(&self) -> &'static [&'static str] {
        NATIVE_KEYS
    }

    fn encode_request(&self, request: &Request) -> Result<Map<String, Value>> {
        let opts = ZaiChatOptions::parse(&request.native)?;
        let mut body = openai_chat::encode_request(request)?;

        if let Some(t) = opts.thinking {
            let map: Map<String, Value> = [
                t.kind
                    .map(|k| ("type".to_owned(), Value::String(k.to_owned()))),
                t.clear_thinking
                    .map(|c| ("clear_thinking".to_owned(), Value::Bool(c))),
            ]
            .into_iter()
            .flatten()
            .collect();
            body.insert("thinking".into(), Value::Object(map));
        }
        let has_tools = body
            .get("tools")
            .and_then(Value::as_array)
            .is_some_and(|a| !a.is_empty());
        if let Some(ts) = opts
            .tool_stream
            .or_else(|| (has_tools && supports_tool_streaming(request.model.id())).then_some(true))
        {
            body.insert("tool_stream".into(), Value::Bool(ts));
        }
        if let Some(v) = opts.do_sample {
            body.insert("do_sample".into(), Value::Bool(v));
        }
        if let Some(ty) = opts.response_format_type {
            body.insert(
                "response_format".into(),
                Value::Object(
                    std::iter::once(("type".to_owned(), Value::String(ty.to_owned()))).collect(),
                ),
            );
        }
        if let Some(v) = opts.request_id {
            body.insert("request_id".into(), Value::String(v.to_owned()));
        }
        if let Some(v) = opts.user_id {
            body.insert("user_id".into(), Value::String(v.to_owned()));
        }

        Ok(body)
    }

    fn decode_stream(&self, request: &Request, response: ExecutedResponse) -> EventStream {
        openai_chat::decode_stream(request, response)
    }
}
