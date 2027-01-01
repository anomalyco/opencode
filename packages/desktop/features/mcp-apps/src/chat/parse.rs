//! Boundary validation, sanitization, and escaping for `ui/message` and `ui/update-model-context`.

use std::collections::hash_map::DefaultHasher;
use std::hash::{Hash, Hasher};
use std::sync::Arc;

use base64::Engine as _;
use serde_json::Value;

const MAX_CONTEXT_BYTES: usize = 32 * 1024;
const MAX_MESSAGE_TEXT_BYTES: usize = 64 * 1024;
const MAX_MESSAGE_IMAGES: usize = 4;
const MAX_MESSAGE_IMAGE_BYTES: usize = 1024 * 1024;
const SUMMARY_MAX_CHARS: usize = 120;

#[derive(Clone, Debug)]
pub(super) struct MessageImage {
    pub(super) mime: &'static str,
    pub(super) ext: &'static str,
    pub(super) bytes: Arc<[u8]>,
}

pub(super) struct ParsedMessage {
    pub(super) text: String,
    pub(super) images: Vec<MessageImage>,
}

pub(super) struct ParsedContext {
    pub(super) body: String,
    pub(super) summary: String,
    pub(super) hash: u64,
}

pub(super) fn parse_message(params: Option<&Value>) -> Result<ParsedMessage, &'static str> {
    let Some(obj) = params.and_then(Value::as_object) else {
        return Err("ui/message params must be an object");
    };
    if obj.get("role").and_then(Value::as_str) != Some("user") {
        return Err("ui/message role must be \"user\"");
    }
    // `spec.types.ts` / ext-apps SDK sends `ContentBlock[]`; the 2026-01-26 prose snippet shows a
    // single `ContentBlock` object. Accept both.
    let blocks = match obj.get("content") {
        Some(Value::Array(items)) => items.as_slice(),
        Some(v @ Value::Object(_)) => std::slice::from_ref(v),
        _ => return Err("ui/message content must be an array of content blocks"),
    };
    let (mut texts, mut text_bytes) = (Vec::new(), 0usize);
    let (mut images, mut image_bytes) = (Vec::new(), 0usize);
    for block in blocks {
        let Some(b) = block.as_object() else { return Err("Invalid content block") };
        match b.get("type").and_then(Value::as_str) {
            Some("text") => {
                let Some(t) = b.get("text").and_then(Value::as_str) else {
                    return Err("Text content block needs a text string");
                };
                text_bytes = text_bytes.saturating_add(t.len());
                if text_bytes > MAX_MESSAGE_TEXT_BYTES {
                    return Err("Message text exceeds 64 KiB limit");
                }
                texts.push(t);
            }
            Some("image") => {
                if images.len() >= MAX_MESSAGE_IMAGES {
                    return Err("Too many image blocks in ui/message");
                }
                let Some((mime, ext)) = b.get("mimeType").and_then(Value::as_str).and_then(allowed_image_mime) else {
                    return Err("Unsupported image mimeType");
                };
                let Some(data) = b.get("data").and_then(Value::as_str) else {
                    return Err("Image content block needs base64 data");
                };
                let Ok(decoded) = base64::engine::general_purpose::STANDARD.decode(data.trim()) else {
                    return Err("Invalid base64 image data");
                };
                if decoded.is_empty() {
                    return Err("Image content block is empty");
                }
                image_bytes = image_bytes.saturating_add(decoded.len());
                if image_bytes > MAX_MESSAGE_IMAGE_BYTES {
                    return Err("Image data exceeds 1 MiB limit");
                }
                images.push(MessageImage { mime, ext, bytes: Arc::from(decoded) });
            }
            _ => return Err("Unsupported content block type"),
        }
    }
    let joined = texts.join("\n\n");
    let text = if joined.trim().is_empty() { String::new() } else { joined };
    if text.is_empty() && images.is_empty() {
        return Err("ui/message content cannot be empty");
    }
    Ok(ParsedMessage { text, images })
}

pub(super) fn parse_model_context(params: Option<&Value>) -> Result<Option<ParsedContext>, &'static str> {
    let Some(params) = params else { return Ok(None) };
    let Some(obj) = params.as_object() else {
        return Err("ui/update-model-context params must be an object");
    };
    let (mut texts, mut text_bytes) = (Vec::new(), 0usize);
    match obj.get("content") {
        None | Some(Value::Null) => {}
        Some(Value::Array(items)) => {
            for block in items {
                let Some(b) = block.as_object() else { return Err("Invalid content block") };
                if b.get("type").and_then(Value::as_str) != Some("text") {
                    return Err("Unsupported content block type");
                }
                let Some(t) = b.get("text").and_then(Value::as_str) else {
                    return Err("Text content block needs a text string");
                };
                text_bytes = text_bytes.saturating_add(t.len());
                if text_bytes > MAX_CONTEXT_BYTES {
                    return Err("Model context exceeds 32 KiB limit");
                }
                if !t.trim().is_empty() {
                    texts.push(t);
                }
            }
        }
        Some(_) => return Err("ui/update-model-context content must be an array"),
    }
    let structured = match obj.get("structuredContent") {
        None | Some(Value::Null) => None,
        Some(Value::Object(map)) if map.is_empty() => None,
        Some(Value::Object(map)) => {
            Some(serde_json::to_string(map).map_err(|_| "Invalid structuredContent")?)
        }
        Some(_) => return Err("ui/update-model-context structuredContent must be an object"),
    };
    let text = texts.join("\n\n");
    let (body, summary_src) = match (text.is_empty(), structured.as_deref()) {
        (true, None) => return Ok(None),
        (false, None) => (text.clone(), text.as_str()),
        (true, Some(json)) => (format!("Structured content (JSON):\n{json}"), json),
        (false, Some(json)) => (format!("{text}\n\nStructured content (JSON):\n{json}"), text.as_str()),
    };
    if body.len() > MAX_CONTEXT_BYTES {
        return Err("Model context exceeds 32 KiB limit");
    }
    let summary = one_line_summary(summary_src);
    let mut h = DefaultHasher::new();
    body.hash(&mut h);
    Ok(Some(ParsedContext { body, summary, hash: h.finish() }))
}

fn allowed_image_mime(raw: &str) -> Option<(&'static str, &'static str)> {
    let base = raw.split(';').next()?.trim();
    if base.eq_ignore_ascii_case("image/png") {
        Some(("image/png", "png"))
    } else if base.eq_ignore_ascii_case("image/jpeg") {
        Some(("image/jpeg", "jpg"))
    } else if base.eq_ignore_ascii_case("image/webp") {
        Some(("image/webp", "webp"))
    } else if base.eq_ignore_ascii_case("image/gif") {
        Some(("image/gif", "gif"))
    } else {
        None
    }
}

fn is_hidden_format(c: char) -> bool {
    matches!(c, '\u{061c}' | '\u{200b}'..='\u{200f}' | '\u{202a}'..='\u{202e}' | '\u{2060}' | '\u{2066}'..='\u{2069}' | '\u{feff}')
}

pub(super) fn strip_bidi(s: &str, keep_newlines: bool) -> String {
    s.chars()
        .filter(|&c| !is_hidden_format(c) && (!c.is_control() || (keep_newlines && (c == '\n' || c == '\t'))))
        .collect()
}

fn one_line_summary(s: &str) -> String {
    let mut out = String::new();
    let (mut pending_space, mut count) = (false, 0usize);
    for c in s.chars() {
        if is_hidden_format(c) {
            continue;
        }
        if c.is_whitespace() || c.is_control() {
            pending_space = !out.is_empty();
            continue;
        }
        if pending_space {
            if count >= SUMMARY_MAX_CHARS {
                out.push('\u{2026}');
                return out;
            }
            out.push(' ');
            count += 1;
            pending_space = false;
        }
        if count >= SUMMARY_MAX_CHARS {
            out.push('\u{2026}');
            return out;
        }
        out.push(c);
        count += 1;
    }
    out
}

pub(super) fn truncate_chars(s: &str, max: usize) -> String {
    match s.char_indices().nth(max) {
        Some((idx, _)) => format!("{}\u{2026}", &s[..idx]),
        None => s.to_owned(),
    }
}

pub(super) fn escape_attr(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for c in s.chars() {
        if is_hidden_format(c) || c.is_control() {
            continue;
        }
        match c {
            '&' => out.push_str("&amp;"),
            '"' => out.push_str("&quot;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            _ => out.push(c),
        }
    }
    out
}

pub(super) fn push_escaped_body(out: &mut String, body: &str) {
    const NEEDLE: &[u8] = b"</mcp-app-context";
    let bytes = body.as_bytes();
    let (mut last, mut i) = (0usize, 0usize);
    while i + NEEDLE.len() <= bytes.len() {
        if bytes[i] == b'<' && bytes[i..i + NEEDLE.len()].eq_ignore_ascii_case(NEEDLE) {
            out.push_str(&body[last..i]);
            out.push_str("<\\/");
            last = i + 2;
            i += NEEDLE.len();
        } else {
            i += 1;
        }
    }
    out.push_str(&body[last..]);
}
