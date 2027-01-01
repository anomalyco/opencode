//! Meta Responses dialect (`POST /responses`, HTTP/SSE only).
//!
//! Port of `packages/ai/src/protocols/meta-responses.ts`.

use std::sync::Arc;

use base64::Engine as _;
use base64::engine::general_purpose::STANDARD;
use serde_json::{Map, Value, json};

use crate::api::{Api, LanguageProtocol};
use crate::error::{AiError, Result};
use crate::protocols::open_responses::{
    self, DialectAdapter, ParserState, ProviderAdapter, emit_hosted_tool_done,
    is_common_hosted_item,
};
use crate::protocols::regional_shared::{parse_opt_bool, parse_opt_obj, parse_opt_str};
use crate::schema::events::{EventStream, StreamEvent};
use crate::schema::media::{MediaKind, detect_media_type};
use crate::schema::messages::{
    AssistantContentPart, AssistantMessage, MediaPart, Message, ToolResultPart,
};
use crate::schema::request::TextRequest;
use crate::schema::tools::{ToolDefinition, ToolResultContentPart, ToolResultValue};
use crate::transport::ExecutedResponse;

const ADAPTER: &str = "meta-responses";
const NAME: &str = "Meta Responses";

/// Parsed Meta `web_search` hosted tool definition (shared with `meta_messages`).
pub(crate) struct MetaWebSearchTool<'a> {
    pub(crate) search_context_size: Option<&'a str>,
    pub(crate) user_location: Option<Map<String, Value>>,
}

impl<'a> MetaWebSearchTool<'a> {
    pub(crate) fn parse(meta: &'a Map<String, Value>) -> Result<Self> {
        if meta.get("type").and_then(Value::as_str) != Some("web_search") {
            return Err(AiError::invalid_request(
                "Invalid Meta native tool: expected type `web_search`",
            ));
        }
        let search_context_size = parse_opt_str(meta, "search_context_size")?;
        let user_location = parse_opt_obj(meta, "user_location")?
            .map(|loc| {
                if loc.get("type").and_then(Value::as_str) != Some("approximate") {
                    return Err(AiError::invalid_request(
                        "Invalid Meta web_search `user_location.type`: expected `approximate`",
                    ));
                }
                let mut loc_out = Map::new();
                loc_out.insert("type".into(), Value::String("approximate".into()));
                for field in ["city", "region", "country", "timezone"] {
                    if let Some(v) = parse_opt_str(loc, field)? {
                        loc_out.insert(field.into(), Value::String(v.to_owned()));
                    }
                }
                Ok::<_, AiError>(loc_out)
            })
            .transpose()?;
        Ok(Self {
            search_context_size,
            user_location,
        })
    }

    fn into_wire(self) -> Map<String, Value> {
        std::iter::once(("type".to_owned(), Value::String("web_search".into())))
            .chain(self.search_context_size.map(|s| {
                (
                    "search_context_size".to_owned(),
                    Value::String(s.to_owned()),
                )
            }))
            .chain(
                self.user_location
                    .map(|loc| ("user_location".to_owned(), Value::Object(loc))),
            )
            .collect()
    }
}

enum MetaHostedTool<'a> {
    WebSearch(MetaWebSearchTool<'a>),
    ImageGeneration(Map<String, Value>),
}

impl<'a> MetaHostedTool<'a> {
    fn parse(native: &'a Map<String, Value>, tool_name: &str) -> Result<Self> {
        let meta = native
            .get("meta")
            .and_then(Value::as_object)
            .ok_or_else(|| {
                AiError::invalid_request(format!(
                    "{NAME} does not support provider-native tool {tool_name}"
                ))
            })?;
        match meta.get("type").and_then(Value::as_str) {
            Some("web_search") => Ok(Self::WebSearch(MetaWebSearchTool::parse(meta)?)),
            Some("image_generation") => {
                let mut out = Map::new();
                out.insert("type".into(), Value::String("image_generation".into()));
                for field in ["size", "output_format", "reasoning_strength"] {
                    if let Some(v) = parse_opt_str(meta, field)? {
                        out.insert(field.into(), Value::String(v.to_owned()));
                    }
                }
                for field in ["enable_image_search", "enable_web_search", "enable_shell"] {
                    if let Some(v) = parse_opt_bool(meta, field)? {
                        out.insert(field.into(), Value::Bool(v));
                    }
                }
                Ok(Self::ImageGeneration(out))
            }
            other => Err(AiError::invalid_request(format!(
                "Unsupported Meta native tool type: {other:?}"
            ))),
        }
    }

    fn into_value(self) -> Value {
        match self {
            Self::WebSearch(ws) => Value::Object(ws.into_wire()),
            Self::ImageGeneration(map) => Value::Object(map),
        }
    }
}

fn is_image_item(item: &Map<String, Value>) -> bool {
    item.get("type").and_then(Value::as_str) == Some("image_generation_call")
        && item.get("id").and_then(Value::as_str).is_some()
}

struct MetaResponsesAdapter;

impl ProviderAdapter for MetaResponsesAdapter {
    fn id(&self) -> &'static str {
        ADAPTER
    }

    fn name(&self) -> &'static str {
        NAME
    }

    fn lower_media(&self, part: &MediaPart, _request: &TextRequest) -> Option<Value> {
        if part.media.kind() != MediaKind::Audio {
            return None;
        }
        let url = part.media.wire_url()?;
        Some(json!({ "type": "input_audio", "audio_url": url }))
    }

    fn restore_hosted_tool_item(&self, item: &Value) -> Option<Value> {
        let obj = item.as_object()?;
        (is_common_hosted_item(obj) || is_image_item(obj)).then(|| item.clone())
    }
}

impl DialectAdapter for MetaResponsesAdapter {
    fn lower_native_tool(&self, tool: &ToolDefinition) -> Option<Result<Value>> {
        let native = tool.native.as_ref()?;
        Some(MetaHostedTool::parse(native, &tool.name).map(MetaHostedTool::into_value))
    }

    fn has_stream_hooks(&self) -> bool {
        true
    }

    fn intercept_event(
        &self,
        state: &mut ParserState,
        event: &mut Map<String, Value>,
        raw_str: &str,
    ) -> Result<Option<Vec<StreamEvent>>> {
        let ev_type = event
            .get("type")
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_owned();

        if ev_type == "response.output_item.done" {
            let item_id = event
                .get("item")
                .and_then(Value::as_object)
                .and_then(|i| i.get("id"))
                .and_then(Value::as_str)
                .map(str::to_owned);
            if let Some(ref id) = item_id
                && state.completed_items.contains(id)
            {
                return Ok(Some(Vec::new()));
            }
            if let Some(item) = event.get("item").and_then(Value::as_object)
                && let Some(events) = handle_hosted_done(state, item)?
            {
                if let Some(id) = item_id {
                    state.completed_items.insert(id);
                }
                return Ok(Some(events));
            }
            if let Some(id) = item_id {
                state.completed_items.insert(id);
            }
            return Ok(None);
        }

        if ev_type == "response.completed" {
            let mut recovered = Vec::new();
            let output_items = event
                .get("response")
                .and_then(Value::as_object)
                .and_then(|r| r.get("output"))
                .and_then(Value::as_array)
                .cloned()
                .unwrap_or_default();

            for (index, raw_item) in output_items.into_iter().enumerate() {
                let Some(item_obj) = raw_item.as_object() else {
                    continue;
                };
                let mut synth = Map::new();
                synth.insert(
                    "type".into(),
                    Value::String("response.output_item.done".into()),
                );
                synth.insert("output_index".into(), Value::Number((index as u64).into()));
                synth.insert("item".into(), Value::Object(item_obj.clone()));
                state.normalize_event(&mut synth)?;
                let Some(norm_item) = synth.get("item").and_then(Value::as_object) else {
                    continue;
                };
                let Some(norm_id) = norm_item.get("id").and_then(Value::as_str) else {
                    continue;
                };
                let slot_completed = state
                    .output_item_id(index)
                    .is_some_and(|slot_id| state.completed_items.contains(slot_id));
                if state.completed_items.contains(norm_id) || slot_completed {
                    continue;
                }
                let item_events = if let Some(hosted) = handle_hosted_done(state, norm_item)? {
                    hosted
                } else {
                    let evs = state.handle_output_item_done(norm_item, norm_id)?;
                    attach_annotations(state, &synth, evs)?
                };
                recovered.extend(item_events);
                state.completed_items.insert(norm_id.to_owned());
            }

            recovered.extend(state.step_default(event, raw_str)?);
            return Ok(Some(recovered));
        }

        Ok(None)
    }

    fn post_process_events(
        &self,
        state: &ParserState,
        event: &Map<String, Value>,
        events: Vec<StreamEvent>,
    ) -> Result<Vec<StreamEvent>> {
        attach_annotations(state, event, events)
    }
}

fn handle_hosted_done(
    state: &ParserState,
    item: &Map<String, Value>,
) -> Result<Option<Vec<StreamEvent>>> {
    match item.get("type").and_then(Value::as_str) {
        Some("web_search_call") => {
            let input = item
                .get("action")
                .filter(|v| !v.is_null())
                .cloned()
                .unwrap_or_else(|| json!({}));
            Ok(Some(emit_hosted_tool_done(
                state,
                item,
                "web_search",
                input,
                None,
            )))
        }
        Some("image_generation_call") => {
            if !is_image_item(item) {
                return Err(AiError::invalid_output(
                    ADAPTER,
                    "Meta returned an invalid image item",
                    serde_json::to_string(item).ok(),
                ));
            }
            if let Some(err) = item.get("error").filter(|v| !v.is_null()) {
                return Ok(Some(emit_hosted_tool_done(
                    state,
                    item,
                    "image_generation",
                    json!({}),
                    Some(ToolResultValue::error_from_value(err.clone())),
                )));
            }
            let result_b64 = item
                .get("result")
                .and_then(Value::as_str)
                .filter(|s| !s.is_empty())
                .ok_or_else(|| {
                    AiError::invalid_output(
                        ADAPTER,
                        "Meta returned an image without data",
                        serde_json::to_string(item).ok(),
                    )
                })?;
            let decoded = STANDARD.decode(result_b64).map_err(|_| {
                AiError::invalid_output(
                    ADAPTER,
                    "Meta returned invalid image base64",
                    serde_json::to_string(item).ok(),
                )
            })?;
            let mime = match item.get("output_format").and_then(Value::as_str) {
                Some(fmt) => format!("image/{fmt}"),
                None => detect_media_type(&decoded)
                    .unwrap_or("application/octet-stream")
                    .to_owned(),
            };
            let result = ToolResultValue::Content {
                value: vec![ToolResultContentPart::File {
                    uri: Some(format!("data:{mime};base64,{result_b64}")),
                    data: None,
                    mime,
                    filename: None,
                }],
            };
            Ok(Some(emit_hosted_tool_done(
                state,
                item,
                "image_generation",
                json!({}),
                Some(result),
            )))
        }
        _ => Ok(None),
    }
}

fn attach_annotations(
    state: &ParserState,
    event: &Map<String, Value>,
    events: Vec<StreamEvent>,
) -> Result<Vec<StreamEvent>> {
    if event.get("type").and_then(Value::as_str) != Some("response.output_item.done") {
        return Ok(events);
    }
    let Some(item) = event.get("item").and_then(Value::as_object) else {
        return Ok(events);
    };
    if item.get("type").and_then(Value::as_str) != Some("message") {
        return Ok(events);
    }
    let invalid = || {
        AiError::invalid_output(
            ADAPTER,
            "Meta returned invalid message annotations",
            serde_json::to_string(event).ok(),
        )
    };
    let content = item
        .get("content")
        .and_then(Value::as_array)
        .ok_or_else(invalid)?;
    let mut annotations: Vec<Value> = Vec::new();
    for part in content {
        let part = part.as_object().ok_or_else(invalid)?;
        if let Some(ann) = part.get("annotations") {
            let arr = ann.as_array().ok_or_else(invalid)?;
            if arr.iter().any(|a| !a.is_object()) {
                return Err(invalid());
            }
            annotations.extend(arr.iter().cloned());
        }
    }
    if annotations.is_empty() {
        return Ok(events);
    }
    Ok(events
        .into_iter()
        .map(|ev| match ev {
            StreamEvent::TextEnd(mut te) => {
                let mut native = te.native.unwrap_or_default();
                native
                    .entry(state.metadata_key().to_owned())
                    .or_default()
                    .insert("annotations".into(), Value::Array(annotations.clone()));
                te.native = Some(native);
                StreamEvent::TextEnd(te)
            }
            other => other,
        })
        .collect())
}

pub struct MetaResponsesProtocol;

pub fn api() -> Api {
    Api::language("responses", Arc::new(MetaResponsesProtocol))
}

impl LanguageProtocol for MetaResponsesProtocol {
    fn id(&self) -> &'static str {
        ADAPTER
    }

    fn media_support(&self) -> Option<crate::MediaSupport> {
        Some(crate::MediaSupport::ALL)
    }

    fn path(&self) -> &'static str {
        open_responses::PATH
    }

    fn supports_effort_updates(&self, request: &TextRequest) -> bool {
        open_responses::OpenResponsesProtocol.supports_effort_updates(request)
    }

    fn encode_request(&self, request: &TextRequest) -> Result<Map<String, Value>> {
        let key = request.model.metadata_key();
        let mut rewritten = request.clone();
        rewritten.messages = request
            .messages
            .iter()
            .map(|msg| match msg {
                Message::Assistant(assistant) => {
                    let content = assistant
                        .content
                        .iter()
                        .map(|part| match part {
                            AssistantContentPart::ToolResult(tr)
                                if tr.provider_executed == Some(true)
                                    && tr.name == "image_generation"
                                    && matches!(tr.result, ToolResultValue::Content { .. })
                                    && tr
                                        .native
                                        .as_ref()
                                        .and_then(|m| m.get(key))
                                        .and_then(|m| m.get("itemId"))
                                        .and_then(Value::as_str)
                                        == Some(tr.id.as_str()) =>
                            {
                                // Meta's signed image ID carries edit state; replay the handle,
                                // not the image bytes as a user message.
                                AssistantContentPart::ToolResult(ToolResultPart {
                                    result: ToolResultValue::Json {
                                        value: json!({
                                            "type": "image_generation_call",
                                            "id": tr.id,
                                            "status": "completed",
                                            "result": null,
                                        }),
                                    },
                                    ..tr.clone()
                                })
                            }
                            other => other.clone(),
                        })
                        .collect();
                    Message::Assistant(AssistantMessage {
                        content,
                        native: assistant.native.clone(),
                    })
                }
                other => other.clone(),
            })
            .collect();

        open_responses::encode_request_with_dialect(&rewritten, &MetaResponsesAdapter)
    }

    fn decode_stream(&self, request: &TextRequest, response: ExecutedResponse) -> EventStream {
        open_responses::decode_stream_with_dialect(
            request,
            response,
            Arc::new(MetaResponsesAdapter),
        )
    }
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use crate::protocols::open_responses::lower_media;
    use crate::schema::media::MediaAsset;
    use crate::schema::messages::MediaPart;

    #[test]
    fn lowers_inline_and_url_audio_as_input_audio() {
        let model = crate::providers::meta::Meta::from_env()
            .api_key("test")
            .model("muse-spark-1.3");
        let req = crate::TextRequest::prompt(model, "hi");

        let inline = MediaPart::new(MediaAsset::from_base64("UklGRg==", "audio/wav"));
        assert_eq!(
            lower_media(&inline, &req, &super::MetaResponsesAdapter).unwrap(),
            json!({ "type": "input_audio", "audio_url": "data:audio/wav;base64,UklGRg==" })
        );

        let url = MediaPart::new(
            MediaAsset::from_url("https://example.test/clip.mp3").media_type("audio/mpeg"),
        );
        assert_eq!(
            lower_media(&url, &req, &super::MetaResponsesAdapter).unwrap(),
            json!({ "type": "input_audio", "audio_url": "https://example.test/clip.mp3" })
        );

        let pdf = MediaPart::new(
            MediaAsset::from_url("https://example.test/doc.pdf").media_type("application/pdf"),
        );
        assert_eq!(
            lower_media(&pdf, &req, &super::MetaResponsesAdapter).unwrap(),
            json!({ "type": "input_file", "file_url": "https://example.test/doc.pdf" })
        );
    }
}
