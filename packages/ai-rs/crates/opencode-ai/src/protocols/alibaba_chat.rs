//! Alibaba Model Studio Chat Completions dialect (`POST /chat/completions`, HTTP/SSE).
//!
//! Port of `packages/ai/src/protocols/alibaba-chat.ts`.

use std::sync::Arc;

use serde_json::{Map, Value};

use crate::api::{Api, LanguageProtocol};
use crate::error::{AiError, Result};
use crate::protocols::openai_chat;
use crate::protocols::regional_shared::{
    fit_thinking_budget, parse_opt_bool, parse_opt_f64, parse_opt_i64, parse_opt_obj, parse_opt_str,
};
use crate::protocols::shared::json_number_f64;
use crate::schema::events::EventStream;
use crate::schema::options::{
    CacheTarget, Capabilities, Compatibility, ExplicitCacheCapability, MaxTokensField,
};
use crate::schema::request::Request;
use crate::transport::ExecutedResponse;

const ADAPTER: &str = "alibaba-chat";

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
    // Alibaba Chat dialect keys
    "enableThinking",
    "thinkingBudget",
    "preserveThinking",
    "clearThinking",
    "thinking",
    "toolStream",
    "repetitionPenalty",
    "responseFormat",
    "enableSearch",
    "searchOptions",
];

struct AlibabaThinking<'a> {
    kind: &'a str,
}

struct AlibabaResponseFormat<'a> {
    kind: &'a str,
    json_schema: Option<&'a Map<String, Value>>,
}

struct AlibabaSearchOptions<'a> {
    forced_search: Option<bool>,
    search_strategy: Option<&'a str>,
    enable_search_extension: Option<bool>,
}

struct AlibabaChatOptions<'a> {
    enable_thinking: Option<bool>,
    thinking_budget: Option<i64>,
    preserve_thinking: Option<bool>,
    clear_thinking: Option<bool>,
    thinking: Option<AlibabaThinking<'a>>,
    tool_stream: Option<bool>,
    parallel_tool_calls: Option<bool>,
    repetition_penalty: Option<f64>,
    response_format: Option<AlibabaResponseFormat<'a>>,
    enable_search: Option<bool>,
    search_options: Option<AlibabaSearchOptions<'a>>,
}

impl<'a> AlibabaChatOptions<'a> {
    fn parse(native: &'a Map<String, Value>) -> Result<Self> {
        let _reasoning_effort = parse_opt_str(native, "reasoningEffort")?;
        let thinking = parse_opt_obj(native, "thinking")?
            .map(|obj| {
                let kind = parse_opt_str(obj, "type")?.ok_or_else(|| {
                    AiError::invalid_request("Invalid option `thinking.type`: expected string")
                })?;
                Ok::<_, AiError>(AlibabaThinking { kind })
            })
            .transpose()?;
        let response_format = parse_opt_obj(native, "responseFormat")?
            .map(|obj| {
                let kind = parse_opt_str(obj, "type")?.ok_or_else(|| {
                    AiError::invalid_request(
                        "Invalid option `responseFormat.type`: expected string",
                    )
                })?;
                Ok::<_, AiError>(AlibabaResponseFormat {
                    kind,
                    json_schema: parse_opt_obj(obj, "json_schema")?,
                })
            })
            .transpose()?;
        let search_options = parse_opt_obj(native, "searchOptions")?
            .map(|obj| {
                Ok::<_, AiError>(AlibabaSearchOptions {
                    forced_search: parse_opt_bool(obj, "forced_search")?,
                    search_strategy: parse_opt_str(obj, "search_strategy")?,
                    enable_search_extension: parse_opt_bool(obj, "enable_search_extension")?,
                })
            })
            .transpose()?;

        Ok(Self {
            enable_thinking: parse_opt_bool(native, "enableThinking")?,
            thinking_budget: parse_opt_i64(native, "thinkingBudget")?,
            preserve_thinking: parse_opt_bool(native, "preserveThinking")?,
            clear_thinking: parse_opt_bool(native, "clearThinking")?,
            thinking,
            tool_stream: parse_opt_bool(native, "toolStream")?,
            parallel_tool_calls: parse_opt_bool(native, "parallelToolCalls")?,
            repetition_penalty: parse_opt_f64(native, "repetitionPenalty")?,
            response_format,
            enable_search: parse_opt_bool(native, "enableSearch")?,
            search_options,
        })
    }
}

pub fn compatibility() -> Compatibility {
    Compatibility {
        max_tokens_field: Some(MaxTokensField::MaxCompletionTokens),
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

pub struct AlibabaChatProtocol;

pub fn api() -> Api {
    Api::language("chat-completions", Arc::new(AlibabaChatProtocol)).with(|o| {
        o.capabilities = capabilities();
        o.compatibility = compatibility();
    })
}

impl LanguageProtocol for AlibabaChatProtocol {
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
        let opts = AlibabaChatOptions::parse(&request.native)?;
        let explicit_cache = request
            .model
            .id()
            .to_ascii_lowercase()
            .starts_with("qwen")
            .then(|| ExplicitCacheCapability::Configured {
                max_breakpoints: None,
                targets: Some(vec![CacheTarget::System, CacheTarget::Messages]),
            });

        let mut body = openai_chat::encode_request_with(
            request,
            openai_chat::EncodeOptions { explicit_cache },
        )?;

        if let Some(v) = opts.enable_thinking {
            body.insert("enable_thinking".into(), Value::Bool(v));
        }
        if let Some(budget) = opts.thinking_budget {
            let fitted = fit_thinking_budget(budget, request.max_tokens, 1);
            body.insert("thinking_budget".into(), Value::Number(fitted.into()));
        }
        if let Some(v) = opts.preserve_thinking {
            body.insert("preserve_thinking".into(), Value::Bool(v));
        }
        if let Some(v) = opts.clear_thinking {
            body.insert("clear_thinking".into(), Value::Bool(v));
        }
        if let Some(t) = opts.thinking {
            body.insert(
                "thinking".into(),
                Value::Object(
                    std::iter::once(("type".to_owned(), Value::String(t.kind.to_owned())))
                        .collect(),
                ),
            );
        }
        if let Some(v) = opts.tool_stream {
            body.insert("tool_stream".into(), Value::Bool(v));
        }
        if let Some(v) = opts.parallel_tool_calls.or_else(|| {
            request
                .tool_choice
                .as_ref()
                .and_then(|c| c.parallel_tool_use_disabled().map(|d| !d))
        }) {
            body.insert("parallel_tool_calls".into(), Value::Bool(v));
        }
        if let Some(v) = opts.repetition_penalty.and_then(json_number_f64) {
            body.insert("repetition_penalty".into(), v);
        }
        if let Some(top_k) = request.top_k {
            body.insert("top_k".into(), Value::Number(top_k.into()));
        }
        if let Some(rf) = opts.response_format {
            let map: Map<String, Value> =
                std::iter::once(("type".to_owned(), Value::String(rf.kind.to_owned())))
                    .chain(
                        rf.json_schema
                            .map(|s| ("json_schema".to_owned(), Value::Object(s.clone()))),
                    )
                    .collect();
            body.insert("response_format".into(), Value::Object(map));
        }
        if let Some(v) = opts.enable_search {
            body.insert("enable_search".into(), Value::Bool(v));
        }
        if let Some(so) = opts.search_options {
            let map: Map<String, Value> = [
                so.forced_search
                    .map(|v| ("forced_search".to_owned(), Value::Bool(v))),
                so.search_strategy
                    .map(|v| ("search_strategy".to_owned(), Value::String(v.to_owned()))),
                so.enable_search_extension
                    .map(|v| ("enable_search_extension".to_owned(), Value::Bool(v))),
            ]
            .into_iter()
            .flatten()
            .collect();
            body.insert("search_options".into(), Value::Object(map));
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
                "alibaba_chat::NATIVE_KEYS missing openai_chat key `{key}`"
            );
        }
        assert!(!NATIVE_KEYS.contains(&"previousResponseId"));
        assert!(!NATIVE_KEYS.contains(&"promptCacheRetention"));
    }
}
