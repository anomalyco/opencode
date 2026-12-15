//! Mistral Chat content blocks, shared by the direct and Vertex routes.

use serde_json::{Value, json};

use crate::error::{AiError, Result};
use crate::protocols::shared::tool_result_text;
use crate::schema::media::MediaAsset;
use crate::schema::messages::{ToolResultPart, UserContentPart, UserMessage};
use crate::schema::tools::{ToolResultContentPart, ToolResultValue};

pub(crate) fn supports_media(mime: &str) -> bool {
    !mime.starts_with("video/")
}

pub(crate) fn user(user: &UserMessage) -> Result<Value> {
    let mut content = Vec::with_capacity(user.content.len());
    for part in &user.content {
        match part {
            UserContentPart::Text(t) => content.push(json!({ "type": "text", "text": t.text })),
            UserContentPart::Media(m) => content.push(media(&m.media)?),
        }
    }
    Ok(json!({ "role": "user", "content": collapse(content) }))
}

pub(crate) fn tool(part: &ToolResultPart) -> Result<Value> {
    let ToolResultValue::Content { value } = &part.result else {
        return Ok(Value::String(tool_result_text(part)));
    };
    let mut content = Vec::with_capacity(value.len());
    for item in value {
        match item {
            ToolResultContentPart::Text { text } => {
                content.push(json!({ "type": "text", "text": text }))
            }
            ToolResultContentPart::File {
                uri, data, mime, ..
            } => {
                if let Some(asset) =
                    MediaAsset::from_tool_file(uri.as_deref(), data.as_deref(), mime)
                {
                    content.push(media(&asset)?);
                }
            }
        }
    }
    Ok(collapse(content))
}

fn collapse(parts: Vec<Value>) -> Value {
    if parts.iter().all(|part| part["type"] == "text") {
        return Value::String(
            parts
                .iter()
                .filter_map(|part| part["text"].as_str())
                .collect(),
        );
    }
    Value::Array(parts)
}

fn media(asset: &MediaAsset) -> Result<Value> {
    let mime = asset.media_type.to_ascii_lowercase();
    if mime.starts_with("audio/") {
        let data = asset.inline_base64().ok_or_else(|| {
            AiError::invalid_request(
                "Mistral Chat requires inline media (bytes or base64); url/ref sources must be materialized first",
            )
        })?;
        return Ok(json!({ "type": "input_audio", "input_audio": data }));
    }
    let url = asset.wire_url().ok_or_else(|| {
        AiError::invalid_request("Mistral Chat requires inline media (bytes or base64) or a URL")
    })?;
    if mime.starts_with("image/") {
        return Ok(json!({ "type": "image_url", "image_url": url }));
    }
    if mime == "application/pdf" {
        return Ok(json!({ "type": "document_url", "document_url": url }));
    }
    Err(AiError::invalid_request(format!(
        "Mistral Chat does not support media type {}",
        asset.media_type
    )))
}
