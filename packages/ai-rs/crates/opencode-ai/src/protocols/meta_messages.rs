//! Meta Anthropic-compatible Messages dialect (`POST /messages`, HTTP/SSE).
//!
//! Port of `packages/ai/src/protocols/meta-messages.ts`.

use std::sync::Arc;

use serde_json::{Map, Value};

use crate::api::{Api, LanguageProtocol};
use crate::error::{AiError, Result};
use crate::protocols::anthropic_messages;
use crate::protocols::meta_responses::{
    MetaCodeInterpreterContainer, MetaCodeInterpreterTool, MetaWebSearchTool,
};
use crate::protocols::shared::flatten_tools;
use crate::schema::events::EventStream;
use crate::schema::options::{Capabilities, ExplicitCacheCapability, ToolUpdateKind};
use crate::schema::request::Request;
use crate::transport::ExecutedResponse;

const ADAPTER: &str = "meta-messages";

pub struct MetaMessagesProtocol;

pub fn api() -> Api {
    Api::language("messages", Arc::new(MetaMessagesProtocol)).with(|o| {
        o.capabilities = Capabilities {
            explicit_cache: Some(ExplicitCacheCapability::All),
            ..Capabilities::default()
        };
    })
}

impl LanguageProtocol for MetaMessagesProtocol {
    fn id(&self) -> &'static str {
        ADAPTER
    }

    fn path(&self) -> &'static str {
        anthropic_messages::PATH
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
        let mut body = anthropic_messages::encode_request(request)?;
        let definitions = flatten_tools(&request.tools);

        // Lift video blocks out of tool_result arrays into the enclosing user message content.
        if let Some(Value::Array(messages)) = body.get_mut("messages") {
            for msg_obj in messages.iter_mut().filter_map(Value::as_object_mut) {
                if msg_obj.get("role").and_then(Value::as_str) != Some("user") {
                    continue;
                }
                let Some(Value::Array(content)) = msg_obj.get_mut("content") else {
                    continue;
                };
                let mut videos: Vec<Value> = Vec::new();
                for block_obj in content.iter_mut().filter_map(Value::as_object_mut) {
                    if block_obj.get("type").and_then(Value::as_str) != Some("tool_result") {
                        continue;
                    }
                    if block_obj.get("content").is_some_and(Value::is_array)
                        && let Some(Value::Array(inner)) = block_obj.remove("content")
                    {
                        let (vids, kept): (Vec<Value>, Vec<Value>) =
                            inner.into_iter().partition(|item| {
                                item.get("type").and_then(Value::as_str) == Some("video")
                            });
                        videos.extend(vids);
                        block_obj.insert("content".into(), Value::Array(kept));
                    }
                }
                content.extend(videos);
            }
        }

        // Lower Meta hosted tools (`web_search` without `searchContextSize`, and `code_interpreter` without `fileIds`).
        let mut container: Option<String> = None;
        if let Some(Value::Array(tools)) = body.get_mut("tools") {
            for (tool_val, def) in tools.iter_mut().zip(definitions.iter()) {
                let Some(native) = &def.native else {
                    continue;
                };
                let meta = native
                    .get("meta")
                    .and_then(Value::as_object)
                    .ok_or_else(|| {
                        AiError::invalid_request(format!(
                            "Meta Messages does not support provider-native tool {}",
                            def.name
                        ))
                    })?;
                if meta.get("type").and_then(Value::as_str) == Some("code_interpreter") {
                    let ci = MetaCodeInterpreterTool::parse(meta)?;
                    match ci.container {
                        MetaCodeInterpreterContainer::Id(id) => container = Some(id.to_owned()),
                        MetaCodeInterpreterContainer::Auto { file_ids: Some(_) } => {
                            return Err(AiError::invalid_request(
                                "Meta Messages does not support container fileIds",
                            ));
                        }
                        MetaCodeInterpreterContainer::Auto { file_ids: None } => {}
                    }
                    *tool_val = serde_json::json!({
                        "type": "code_execution_20250522",
                        "name": "code_execution",
                    });
                    continue;
                }
                let search = MetaWebSearchTool::parse(meta)?;
                if search.search_context_size.is_some() {
                    return Err(AiError::invalid_request(
                        "Meta Messages does not support searchContextSize",
                    ));
                }
                let lowered: Map<String, Value> = [
                    ("type".to_owned(), Value::String("web_search".into())),
                    ("name".to_owned(), Value::String("web_search".into())),
                ]
                .into_iter()
                .chain(
                    search
                        .user_location
                        .map(|loc| ("user_location".to_owned(), Value::Object(loc))),
                )
                .collect();
                *tool_val = Value::Object(lowered);
            }
        }
        if let Some(id) = container {
            body.insert("container".into(), Value::String(id));
        }

        Ok(body)
    }

    fn decode_stream(&self, request: &Request, response: ExecutedResponse) -> EventStream {
        anthropic_messages::decode_stream(request, response)
    }
}
