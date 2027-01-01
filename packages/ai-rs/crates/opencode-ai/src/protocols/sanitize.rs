//! NUL byte removal for outgoing request bodies.
//!
//! A shell tool result can legitimately contain a NUL (for example `printf 'HEAD\000multi_ack'`,
//! or `head` over a binary file). The byte is kept in history and replayed on every later request,
//! and providers such as Venice reject the whole body for one (`String must not contain null bytes`),
//! which bricks the session, compaction replays included.
//!
//! The pass runs on the encoded wire body, in [`crate::client`] preparation for language requests
//! and in `MediaBody::apply_to` for media ones, mirroring `sanitizeSurrogates` in
//! `packages/ai/src/route/client.ts`. Rust strings are always valid UTF-8, so only NULs need this.

use serde_json::{Map, Value};

fn strip(text: &mut String) {
    if text.contains('\0') {
        text.retain(|character| character != '\0');
    }
}

/// Whether any string in `value`, nested keys included, still holds a NUL.
fn has_nul(value: &Value) -> bool {
    match value {
        Value::String(text) => text.contains('\0'),
        Value::Array(items) => items.iter().any(has_nul),
        Value::Object(map) => map
            .iter()
            .any(|(key, value)| key.contains('\0') || has_nul(value)),
        _ => false,
    }
}

fn strip_value(value: &mut Value) {
    match value {
        Value::String(text) => strip(text),
        Value::Array(items) => items.iter_mut().for_each(strip_value),
        Value::Object(map) => {
            // Keys are owned by the map, so rebuild it in place to rewrite the ones that need it.
            let entries = std::mem::take(map);
            for (mut key, mut value) in entries {
                strip(&mut key);
                strip_value(&mut value);
                map.insert(key, value);
            }
        }
        _ => {}
    }
}

/// Whether any string in `body`, keys included, still holds a NUL.
pub(crate) fn has_nul_object(body: &Map<String, Value>) -> bool {
    body.iter()
        .any(|(key, value)| key.contains('\0') || has_nul(value))
}

/// Drop NUL bytes from every key and string in `body`. Walks the encoded body rather than the
/// request schema, so a field a protocol adds later is covered without touching this module.
pub(crate) fn strip_nul_object(body: &mut Map<String, Value>) {
    if !has_nul_object(body) {
        return;
    }
    let entries = std::mem::take(body);
    for (mut key, mut value) in entries {
        strip(&mut key);
        strip_value(&mut value);
        body.insert(key, value);
    }
}

#[cfg(test)]
mod tests {
    use serde_json::{Map, Value, json};

    use super::{has_nul_object, strip_nul_object};

    fn body(value: Value) -> Map<String, Value> {
        serde_json::from_value(value).unwrap()
    }

    #[test]
    fn strips_nul_bytes_from_keys_and_nested_strings() {
        let mut body = body(json!({
            "model": "gpt",
            "messages": [{ "role": "user", "content": "HEAD\0multi_ack" }],
            "tool_calls": [{ "arguments": "{\"cmd\":\"a\0b\"}" }],
            "q\0k": { "list": ["\0\0", "v\0"] }
        }));
        assert!(has_nul_object(&body));

        strip_nul_object(&mut body);

        assert_eq!(
            Value::Object(body.clone()),
            json!({
                "model": "gpt",
                "messages": [{ "role": "user", "content": "HEADmulti_ack" }],
                "tool_calls": [{ "arguments": "{\"cmd\":\"ab\"}" }],
                "qk": { "list": ["", "v"] }
            })
        );
        assert!(!has_nul_object(&body));
    }

    #[test]
    fn leaves_clean_bodies_untouched() {
        let clean = body(json!({ "model": "gpt", "messages": [{ "content": "hello" }] }));
        assert!(!has_nul_object(&clean));

        let mut once = clean.clone();
        strip_nul_object(&mut once);
        assert_eq!(once, clean);
    }

    #[cfg(feature = "openai-compatible")]
    #[test]
    fn compiled_language_body_carries_no_nul() {
        use crate::providers::openai_compatible;
        use crate::schema::messages::Message;
        use crate::schema::request::TextRequest;

        let provider =
            openai_compatible::OpenAiCompatible::with_id("openai", "https://api.openai.test/v1")
                .api_key("test");
        let request = TextRequest::messages(
            provider.model("gpt-4.1-mini"),
            vec![Message::user("HEAD\0multi_ack")],
        );

        let compiled = crate::client::compile_request_standalone(&request).unwrap();

        assert!(!has_nul_object(&compiled.body));
        assert!(
            serde_json::to_string(&compiled.body)
                .unwrap()
                .contains("HEADmulti_ack")
        );
    }

    #[cfg(any(any_media_modality, feature = "experimental"))]
    #[test]
    fn multipart_text_fields_drop_nul_bytes() {
        use crate::media::multipart::MultipartForm;

        let mut form = MultipartForm::new();
        form.add_text("model", "whisper\0-1");
        form.add_text("prompt", "a\0b");

        let (_, bytes) = form.encode();
        let text = String::from_utf8(bytes.to_vec()).unwrap();
        assert!(text.contains("whisper-1"));
        assert!(text.contains("\r\n\r\nab\r\n"));
        assert!(!text.contains('\0'));
    }
}
