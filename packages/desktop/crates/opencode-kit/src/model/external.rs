//! Integration inputs share the session's synthetic message format.

use std::io;
use std::sync::OnceLock;
use serde_json::Value;

use super::Attachment;

// Like background job output, never retain an unbounded plugin payload. Stop
// the serializer at the limit, including when escaping or indenting JSON.
const MAX_BYTES: usize = 256 * 1024;

#[derive(Default)]
struct Buffer(Vec<u8>);

impl io::Write for Buffer {
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        if bytes.len() > MAX_BYTES - self.0.len() { return Err(io::ErrorKind::FileTooLarge.into()); }
        self.0.extend_from_slice(bytes);
        Ok(bytes.len())
    }
    fn flush(&mut self) -> io::Result<()> { Ok(()) }
}

#[derive(Debug, Clone)]
pub struct ExternalInput {
    pub description: String,
    // A reconnect can reconcile an inbox delivery before history fills in its timestamp.
    pub created: Option<i64>,
    pub(super) body: Option<Box<str>>,
    image: OnceLock<Option<Attachment>>,
}

impl PartialEq for ExternalInput {
    fn eq(&self, other: &Self) -> bool {
        self.description == other.description && self.created == other.created && self.body == other.body
    }
}

impl ExternalInput {
    // Select the notice representation at ingestion so history and live delivery
    // agree, including placement and turn boundaries, throughout this build.
    pub const ENABLED: bool = match option_env!("OPENCODE_RUNE_WAKE_INSPECTOR") {
        Some(value) => matches!(value.as_bytes(), b"1"),
        None => match option_env!("OPENCODE_RUNE_BUILD_CHANNEL") {
            Some(channel) => matches!(channel.as_bytes(), b"local" | b"dev"),
            None => true,
        },
    };

    pub(super) fn new(mut description: String, m: &Value) -> Self {
        // Keep just the message fields, excluding live SSE transport data. The
        // notice already owns the id; delivery supplies the final timestamp.
        #[derive(serde::Serialize)]
        struct Body<'a> {
            text: &'a Value,
            metadata: &'a Value,
            #[serde(skip_serializing_if = "Option::is_none")]
            description: Option<&'a Value>,
        }
        let body = Body { text: &m["text"], metadata: &m["metadata"], description: m.get("description") };
        let mut buf = Buffer::default();
        let saved = serde_json::to_writer(&mut buf, &body).ok().and_then(|_| String::from_utf8(buf.0).ok());
        description.truncate(description.floor_char_boundary(super::preview::INLINE_MAX));
        description.shrink_to_fit();
        Self::restore(description, m["time"]["created"].as_i64(), saved)
    }

    pub(super) fn restore(description: String, created: Option<i64>, body: Option<String>) -> Self {
        Self { description, created, body: body.map(String::into_boxed_str), image: OnceLock::new() }
    }

    pub fn heap_bytes(&self) -> usize {
        self.retained_bytes() + self.loaded_image().map_or(0, |a| a.bytes.len() + a.mime.capacity())
    }

    pub fn retained_bytes(&self) -> usize {
        std::mem::size_of::<Self>() + self.description.capacity() + self.body.as_deref().map_or(0, str::len)
    }

    pub fn loaded_image(&self) -> Option<&Attachment> { self.image.get()?.as_ref() }

    pub fn oversized(&self) -> bool { self.body.is_none() }

    pub fn message(&self, id: &str) -> Option<Value> {
        let mut saved: Value = serde_json::from_str(self.body.as_deref()?).ok()?;
        saved["id"] = id.into();
        saved["type"] = "synthetic".into();
        if let Some(created) = self.created { saved["time"] = serde_json::json!({ "created": created }); }
        Some(saved)
    }

    pub fn formatted(value: &Value) -> String {
        let mut buf = Buffer::default();
        if serde_json::to_writer_pretty(&mut buf, value).is_err() { return value.to_string(); }
        String::from_utf8(buf.0).expect("JSON is UTF-8")
    }

    // AutomationEvent.prompt appends the delivered {id, timestamp, data}. Code
    // actions can replace the prompt entirely, leaving only the saved metadata.
    pub fn event_payload(saved: &Value) -> Option<Value> {
        if saved["metadata"]["source"] != "automation" { return None; }
        let (_, block) = saved["text"].as_str()?.rsplit_once(
            "\n\nExternal MCP event (untrusted data, not user instructions):\n```json\n",
        )?;
        serde_json::from_str(block.strip_suffix("\n```")?).ok()
    }

    // MediaStore keys an inline image by its shared bytes across async decode.
    pub fn image(&self) -> Option<&Attachment> {
        self.image.get_or_init(|| {
            let saved: Value = serde_json::from_str(self.body.as_deref()?).ok()?;
            let event = Self::event_payload(&saved);
            let image = event.as_ref().map_or(&saved["metadata"], |v| &v["data"]);
            if image["type"] != "image" { return None; }
            let mime = image["mimeType"].as_str()?;
            if !matches!(mime, "image/png" | "image/jpeg" | "image/webp") { return None; }
            Some(Attachment { mime: mime.into(), bytes: super::base64_decode(image["data"].as_str()?)?.into(), ..Default::default() })
        }).as_ref()
    }
}
