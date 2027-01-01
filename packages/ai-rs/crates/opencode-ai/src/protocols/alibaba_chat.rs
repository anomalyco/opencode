//! Alibaba Model Studio Chat Completions dialect (`POST /chat/completions`, HTTP/SSE).
//!
//! Port of `packages/ai/src/protocols/alibaba-chat.ts`.

use std::sync::Arc;

use serde_json::{Map, Value};

use crate::api::{Api, LanguageProtocol};
use crate::error::{AiError, Result};
use crate::protocols::openai_chat;
use crate::protocols::regional_shared::{
    fit_thinking_budget, parse_opt_bool, parse_opt_obj, parse_opt_str,
};
use crate::protocols::shared::json_number_f64;
use crate::schema::events::EventStream;
use crate::schema::native_options::{AlibabaChatOptions, deserialize_options};
use crate::schema::options::{
    CacheTarget, Capabilities, Compatibility, ExplicitCacheCapability, MaxTokensField,
};
use crate::schema::request::TextRequest;
use crate::transport::ExecutedResponse;

const ADAPTER: &str = "alibaba-chat";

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

    fn media_support(&self) -> Option<crate::MediaSupport> {
        Some(crate::MediaSupport::CHAT)
    }

    fn path(&self) -> &'static str {
        "/chat/completions"
    }

    fn encode_request(&self, request: &TextRequest) -> Result<Map<String, Value>> {
        let opts: AlibabaChatOptions = deserialize_options(&request.native_raw, "Alibaba Chat")?;
        let thinking = parse_opt_obj(&request.native_raw, "thinking")?
            .map(|obj| {
                let kind = parse_opt_str(obj, "type")?.ok_or_else(|| {
                    AiError::invalid_request("Invalid option `thinking.type`: expected string")
                })?;
                Ok::<_, AiError>(
                    std::iter::once(("type".to_owned(), Value::String(kind.to_owned()))).collect(),
                )
            })
            .transpose()?;
        let response_format = parse_opt_obj(&request.native_raw, "responseFormat")?
            .map(|obj| {
                let kind = parse_opt_str(obj, "type")?.ok_or_else(|| {
                    AiError::invalid_request(
                        "Invalid option `responseFormat.type`: expected string",
                    )
                })?;
                let json_schema = parse_opt_obj(obj, "json_schema")?;
                Ok::<_, AiError>(
                    std::iter::once(("type".to_owned(), Value::String(kind.to_owned())))
                        .chain(
                            json_schema
                                .map(|s| ("json_schema".to_owned(), Value::Object(s.clone()))),
                        )
                        .collect(),
                )
            })
            .transpose()?;
        let search_options = parse_opt_obj(&request.native_raw, "searchOptions")?
            .map(|obj| {
                Ok::<_, AiError>(
                    [
                        parse_opt_bool(obj, "forced_search")?
                            .map(|v| ("forced_search".to_owned(), Value::Bool(v))),
                        parse_opt_str(obj, "search_strategy")?
                            .map(|v| ("search_strategy".to_owned(), Value::String(v.to_owned()))),
                        parse_opt_bool(obj, "enable_search_extension")?
                            .map(|v| ("enable_search_extension".to_owned(), Value::Bool(v))),
                    ]
                    .into_iter()
                    .flatten()
                    .collect(),
                )
            })
            .transpose()?;
        let explicit_cache = request
            .model
            .id()
            .to_ascii_lowercase()
            .starts_with("qwen")
            .then(|| ExplicitCacheCapability::Configured {
                max_breakpoints: None,
                targets: Some(vec![CacheTarget::System, CacheTarget::Messages]),
            });

        let mut body = openai_chat::encode_request_with_hooks(
            request,
            &openai_chat::LoweringHooks {
                explicit_cache,
                audio_data_url: true,
                ..Default::default()
            },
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
        if let Some(t) = thinking {
            body.insert("thinking".into(), Value::Object(t));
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
        if let Some(rf) = response_format {
            body.insert("response_format".into(), Value::Object(rf));
        }
        if let Some(v) = opts.enable_search {
            body.insert("enable_search".into(), Value::Bool(v));
        }
        if let Some(so) = search_options {
            body.insert("search_options".into(), Value::Object(so));
        }

        Ok(body)
    }

    fn decode_stream(&self, request: &TextRequest, response: ExecutedResponse) -> EventStream {
        openai_chat::decode_stream(request, response)
    }
}
