//! Alibaba Model Studio Responses dialect (`POST /responses`, HTTP/SSE).
//!
//! Port of `packages/ai/src/protocols/alibaba-responses.ts`.

use std::sync::Arc;

use serde_json::{Map, Value, json};

use crate::api::{Api, LanguageProtocol};
use crate::error::{AiError, Result};
use crate::protocols::open_responses::{
    self, DialectAdapter, ParserState, ProviderAdapter, emit_hosted_tool_done,
    is_common_hosted_item,
};
use crate::protocols::regional_shared::{parse_opt_bool, parse_opt_str};
use crate::schema::events::{EventStream, StreamEvent};
use crate::schema::request::Request;
use crate::schema::tools::ToolDefinition;
use crate::transport::ExecutedResponse;

const ADAPTER: &str = "alibaba-responses";

pub const NATIVE_KEYS: &[&str] = &[
    // Inherited Open Responses keys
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
    // Alibaba Responses keys
    "enableThinking",
    "previousResponseId",
    "conversation",
];

enum AlibabaHostedTool {
    WebSearch,
    WebExtractor,
    CodeInterpreter,
}

impl AlibabaHostedTool {
    fn parse(native: &Map<String, Value>, tool_name: &str) -> Result<Self> {
        let alibaba = native
            .get("alibaba")
            .and_then(Value::as_object)
            .ok_or_else(|| {
                AiError::invalid_request(format!(
                    "Alibaba Responses does not support provider-native tool {tool_name}"
                ))
            })?;
        match alibaba.get("type").and_then(Value::as_str) {
            Some("web_search") => Ok(Self::WebSearch),
            Some("web_extractor") => Ok(Self::WebExtractor),
            Some("code_interpreter") => Ok(Self::CodeInterpreter),
            Some(other) => Err(AiError::invalid_request(format!(
                "Unsupported Alibaba hosted tool type `{other}`"
            ))),
            None => Err(AiError::invalid_request(
                "Alibaba hosted tool requires `type`",
            )),
        }
    }

    fn wire_type(self) -> &'static str {
        match self {
            Self::WebSearch => "web_search",
            Self::WebExtractor => "web_extractor",
            Self::CodeInterpreter => "code_interpreter",
        }
    }
}

struct AlibabaResponsesOptions<'a> {
    enable_thinking: Option<bool>,
    previous_response_id: Option<&'a str>,
    conversation: Option<&'a str>,
}

impl<'a> AlibabaResponsesOptions<'a> {
    fn parse(native: &'a Map<String, Value>) -> Result<Self> {
        let _reasoning_effort = parse_opt_str(native, "reasoningEffort")?;
        let _store = parse_opt_bool(native, "store")?;
        Ok(Self {
            enable_thinking: parse_opt_bool(native, "enableThinking")?,
            previous_response_id: parse_opt_str(native, "previousResponseId")?,
            conversation: parse_opt_str(native, "conversation")?,
        })
    }
}

struct AlibabaResponsesAdapter;

impl ProviderAdapter for AlibabaResponsesAdapter {
    fn id(&self) -> &'static str {
        ADAPTER
    }

    fn name(&self) -> &'static str {
        "Alibaba Responses"
    }

    fn restore_hosted_tool_item(&self, item: &Value) -> Option<Value> {
        let obj = item.as_object()?;
        (is_common_hosted_item(obj) || is_web_extractor_item(obj)).then(|| item.clone())
    }
}

impl DialectAdapter for AlibabaResponsesAdapter {
    fn lower_native_tool(&self, tool: &ToolDefinition) -> Option<Result<Value>> {
        let native = tool.native.as_ref()?;
        Some(
            AlibabaHostedTool::parse(native, &tool.name)
                .map(|hosted| json!({ "type": hosted.wire_type() })),
        )
    }

    fn has_stream_hooks(&self) -> bool {
        true
    }

    fn intercept_event(
        &self,
        state: &mut ParserState,
        event: &mut Map<String, Value>,
        _raw_str: &str,
    ) -> Result<Option<Vec<StreamEvent>>> {
        if event.get("type").and_then(Value::as_str) != Some("response.output_item.done") {
            return Ok(None);
        }
        let Some(item) = event.get("item").and_then(Value::as_object) else {
            return Ok(None);
        };
        match item.get("type").and_then(Value::as_str) {
            Some("web_search_call") => {
                let input = item.get("action").cloned().unwrap_or_else(|| json!({}));
                Ok(Some(emit_hosted_tool_done(
                    state,
                    item,
                    "web_search",
                    input,
                    None,
                )))
            }
            Some("code_interpreter_call") => {
                let input: Map<String, Value> = item
                    .get("code")
                    .map(|c| ("code".to_owned(), c.clone()))
                    .into_iter()
                    .collect();
                Ok(Some(emit_hosted_tool_done(
                    state,
                    item,
                    "code_interpreter",
                    Value::Object(input),
                    None,
                )))
            }
            Some("web_extractor_call") => {
                if !is_web_extractor_item(item) {
                    return Err(AiError::invalid_output(
                        ADAPTER,
                        "Alibaba returned an invalid web extraction item",
                        serde_json::to_string(event).ok(),
                    ));
                }
                let input: Map<String, Value> = ["urls", "goal"]
                    .into_iter()
                    .filter_map(|k| item.get(k).map(|v| (k.to_owned(), v.clone())))
                    .collect();
                Ok(Some(emit_hosted_tool_done(
                    state,
                    item,
                    "web_extractor",
                    Value::Object(input),
                    None,
                )))
            }
            _ => Ok(None),
        }
    }
}

fn is_web_extractor_item(item: &Map<String, Value>) -> bool {
    item.get("type").and_then(Value::as_str) == Some("web_extractor_call")
        && item.get("id").and_then(Value::as_str).is_some()
        && item
            .get("urls")
            .is_none_or(|u| u.as_array().is_some_and(|a| a.iter().all(Value::is_string)))
        && item.get("goal").is_none_or(Value::is_string)
}

pub struct AlibabaResponsesProtocol;

pub fn api() -> Api {
    Api::language("responses", Arc::new(AlibabaResponsesProtocol))
}

impl LanguageProtocol for AlibabaResponsesProtocol {
    fn id(&self) -> &'static str {
        ADAPTER
    }

    fn path(&self) -> &'static str {
        open_responses::PATH
    }

    fn native_keys(&self) -> &'static [&'static str] {
        NATIVE_KEYS
    }

    fn supports_effort_updates(&self, request: &Request) -> bool {
        open_responses::OpenResponsesProtocol.supports_effort_updates(request)
    }

    fn encode_request(&self, request: &Request) -> Result<Map<String, Value>> {
        let opts = AlibabaResponsesOptions::parse(&request.native)?;
        let mut body =
            open_responses::encode_request_with_dialect(request, &AlibabaResponsesAdapter)?;

        if let Some(v) = opts.enable_thinking {
            body.insert("enable_thinking".into(), Value::Bool(v));
        }
        if let Some(v) = opts.previous_response_id {
            body.insert("previous_response_id".into(), Value::String(v.to_owned()));
        }
        if let Some(v) = opts.conversation {
            body.insert("conversation".into(), Value::String(v.to_owned()));
        }

        // Model Studio expresses named tool selection through `allowed_tools`.
        if let Some(choice) = body.get("tool_choice")
            && choice.get("type").and_then(Value::as_str) == Some("function")
            && let Some(choice) = body.remove("tool_choice")
        {
            body.insert(
                "tool_choice".into(),
                json!({
                    "type": "allowed_tools",
                    "mode": "required",
                    "tools": [choice],
                }),
            );
        }

        Ok(body)
    }

    fn decode_stream(&self, request: &Request, response: ExecutedResponse) -> EventStream {
        open_responses::decode_stream_with_dialect(
            request,
            response,
            Arc::new(AlibabaResponsesAdapter),
        )
    }
}
