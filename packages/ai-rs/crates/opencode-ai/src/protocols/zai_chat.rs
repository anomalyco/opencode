//! Z.AI Chat Completions dialect (`POST /chat/completions`, HTTP/SSE).
//!
//! Port of `packages/ai/src/protocols/zai-chat.ts`.

use serde_json::{Map, Value};
use std::sync::Arc;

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
    // Z.AI Chat dialect keys
    "thinking",
    "toolStream",
    "doSample",
    "responseFormat",
    "requestID",
    "userID",
];

/// Tool streaming was introduced in GLM-4.6; later versions inherit support.
fn supports_tool_streaming(model_id: &str) -> bool {
    let Some((major, minor)) = parse_glm_version(model_id) else {
        return false;
    };
    major > 4 || (major == 4 && minor >= 6)
}

fn parse_glm_version(model_id: &str) -> Option<(u64, u64)> {
    let bytes = model_id.as_bytes();
    let mut start = 0;
    while start < bytes.len() {
        let rest = &model_id[start..];
        if rest.len() > 4 && rest.as_bytes()[..4].eq_ignore_ascii_case(b"glm-") {
            let after_glm = &rest[4..];
            let major_end = after_glm
                .as_bytes()
                .iter()
                .position(|b| !b.is_ascii_digit())
                .unwrap_or(after_glm.len());
            if major_end > 0 {
                let major: u64 = after_glm[..major_end].parse().ok()?;
                let tail = &after_glm[major_end..];
                let (minor, after_minor) = if let Some(digits) = tail.strip_prefix('.') {
                    let minor_end = digits
                        .as_bytes()
                        .iter()
                        .position(|b| !b.is_ascii_digit())
                        .unwrap_or(digits.len());
                    if minor_end > 0 {
                        (digits[..minor_end].parse().ok()?, &digits[minor_end..])
                    } else {
                        (0, tail)
                    }
                } else {
                    (0, tail)
                };
                if after_minor.is_empty() || after_minor.starts_with('-') {
                    return Some((major, minor));
                }
            }
        }
        match rest.find('/') {
            Some(sep) => start += sep + 1,
            None => break,
        }
    }
    None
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

#[cfg(test)]
mod tests {
    use super::*;
    use crate::protocols::openai_chat;

    #[test]
    fn native_keys_match_openai_chat_without_stale_keys() {
        for key in openai_chat::NATIVE_KEYS {
            assert!(
                NATIVE_KEYS.contains(key),
                "zai_chat::NATIVE_KEYS missing openai_chat key `{key}`"
            );
        }
        assert!(!NATIVE_KEYS.contains(&"previousResponseId"));
        assert!(!NATIVE_KEYS.contains(&"promptCacheRetention"));
    }
}
