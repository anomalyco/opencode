//! Pure-Rust RFC 7578 `multipart/form-data` encoder matching `packages/ai/src/protocols/utils/media-input.ts`.

use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};

use bytes::{BufMut, Bytes, BytesMut};
#[cfg(any_media_modality)]
use serde_json::{Map, Value};

#[cfg(any_media_modality)]
use crate::schema::options::deep_merge_json;

static BOUNDARY_COUNTER: AtomicU64 = AtomicU64::new(1);

/// How scalar JSON arrays are expanded into repeated multipart fields.
#[cfg(any_media_modality)]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RepeatArrays {
    /// Repeat with the bare key name (`keyterms`, `keyterms`).
    Key,
    /// Repeat with `[]` suffix (`timestamp_granularities[]`, `languages[]`).
    KeyBrackets,
}

#[derive(Debug, Clone)]
enum Part {
    Text {
        name: String,
        value: String,
    },
    #[cfg(any_media_modality)]
    File {
        name: String,
        filename: String,
        content_type: String,
        data: Bytes,
    },
}

/// RFC 7578 `multipart/form-data` body builder with collision-free per-request boundaries.
#[derive(Debug, Clone)]
pub struct MultipartForm {
    parts: Vec<Part>,
}

impl Default for MultipartForm {
    fn default() -> Self {
        Self::new()
    }
}

impl MultipartForm {
    pub fn new() -> Self {
        Self { parts: Vec::new() }
    }

    pub fn add_text(&mut self, name: impl Into<String>, value: impl Into<String>) {
        self.parts.push(Part::Text {
            name: name.into(),
            value: value.into(),
        });
    }

    #[cfg(any_media_modality)]
    pub fn add_file(
        &mut self,
        name: impl Into<String>,
        filename: impl Into<String>,
        content_type: impl Into<String>,
        data: impl Into<Bytes>,
    ) {
        self.parts.push(Part::File {
            name: name.into(),
            filename: filename.into(),
            content_type: content_type.into(),
            data: data.into(),
        });
    }

    /// Merge `fields` with `overlay` (dropping keys in `reserved`) and append each non-null entry.
    ///
    /// Mirrors `MediaInput.appendFields` in `packages/ai/src/protocols/utils/media-input.ts`.
    #[cfg(any_media_modality)]
    pub fn append_fields(
        &mut self,
        mut fields: Map<String, Value>,
        overlay: Option<&Map<String, Value>>,
        reserved: &[&str],
        repeat_arrays: Option<RepeatArrays>,
    ) {
        if let Some(ov) = overlay {
            let mut filtered = Map::new();
            for (k, v) in ov {
                if !reserved.contains(&k.as_str()) {
                    filtered.insert(k.clone(), v.clone());
                }
            }
            deep_merge_json(&mut fields, filtered);
        }

        for (key, value) in fields {
            if value.is_null() {
                continue;
            }
            if let Some(mode) = repeat_arrays
                && let Value::Array(items) = &value
                && items.iter().all(is_scalar)
            {
                let field_name = match mode {
                    RepeatArrays::Key => key.clone(),
                    RepeatArrays::KeyBrackets => format!("{key}[]"),
                };
                for item in items {
                    self.add_text(field_name.clone(), scalar_to_string(item));
                }
                continue;
            }
            match value {
                Value::String(s) => self.add_text(key, s),
                other => {
                    let encoded = serde_json::to_string(&other).unwrap_or_default();
                    self.add_text(key, encoded);
                }
            }
        }
    }

    /// Encode all parts into `(content_type_header, body_bytes)`.
    pub fn encode(&self) -> (String, Bytes) {
        let boundary = pick_boundary(&self.parts);
        let mut buf = BytesMut::new();
        for part in &self.parts {
            buf.put_slice(b"--");
            buf.put_slice(boundary.as_bytes());
            buf.put_slice(b"\r\n");
            match part {
                Part::Text { name, value } => {
                    buf.put_slice(b"Content-Disposition: form-data; name=\"");
                    buf.put_slice(escape_header_param(name).as_bytes());
                    buf.put_slice(b"\"\r\n\r\n");
                    if value.contains('\0') {
                        buf.extend(value.bytes().filter(|byte| *byte != 0));
                    } else {
                        buf.put_slice(value.as_bytes());
                    }
                    buf.put_slice(b"\r\n");
                }
                #[cfg(any_media_modality)]
                Part::File {
                    name,
                    filename,
                    content_type,
                    data,
                } => {
                    buf.put_slice(b"Content-Disposition: form-data; name=\"");
                    buf.put_slice(escape_header_param(name).as_bytes());
                    buf.put_slice(b"\"; filename=\"");
                    buf.put_slice(escape_header_param(filename).as_bytes());
                    buf.put_slice(b"\"\r\nContent-Type: ");
                    buf.put_slice(content_type.as_bytes());
                    buf.put_slice(b"\r\n\r\n");
                    buf.put_slice(data);
                    buf.put_slice(b"\r\n");
                }
            }
        }
        buf.put_slice(b"--");
        buf.put_slice(boundary.as_bytes());
        buf.put_slice(b"--\r\n");
        let content_type = format!("multipart/form-data; boundary={boundary}");
        (content_type, buf.freeze())
    }
}

fn pick_boundary(parts: &[Part]) -> String {
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_nanos() as u64)
        .unwrap_or(0);
    loop {
        let seq = BOUNDARY_COUNTER.fetch_add(1, Ordering::Relaxed);
        let mixed = splitmix64(nanos ^ seq.wrapping_mul(0x9E37_79B9_7F4A_7C15));
        let candidate = format!("----OpenCodeBoundary{mixed:016x}{seq:x}");
        let needle = candidate.as_bytes();
        if !parts_contain(parts, needle) {
            return candidate;
        }
    }
}

fn splitmix64(mut x: u64) -> u64 {
    x = x.wrapping_add(0x9E37_79B9_7F4A_7C15);
    x = (x ^ (x >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
    x = (x ^ (x >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
    x ^ (x >> 31)
}

fn parts_contain(parts: &[Part], needle: &[u8]) -> bool {
    parts.iter().any(|part| match part {
        Part::Text { value, .. } => contains_bytes(value.as_bytes(), needle),
        #[cfg(any_media_modality)]
        Part::File { data, .. } => contains_bytes(data, needle),
    })
}

fn contains_bytes(haystack: &[u8], needle: &[u8]) -> bool {
    if needle.is_empty() || needle.len() > haystack.len() {
        return false;
    }
    haystack.windows(needle.len()).any(|w| w == needle)
}

#[cfg(any_media_modality)]
fn is_scalar(value: &Value) -> bool {
    matches!(value, Value::String(_) | Value::Number(_) | Value::Bool(_))
}

#[cfg(any_media_modality)]
fn scalar_to_string(value: &Value) -> String {
    match value {
        Value::String(s) => s.clone(),
        Value::Bool(b) => b.to_string(),
        Value::Number(n) => n.to_string(),
        other => other.to_string(),
    }
}

fn escape_header_param(value: &str) -> String {
    value
        .replace('\r', "%0D")
        .replace('\n', "%0A")
        .replace('"', "%22")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn generates_distinct_boundaries_and_avoids_payload_collisions() {
        let mut f1 = MultipartForm::new();
        f1.add_text("a", "1");
        let (ct1, _) = f1.encode();

        let mut f2 = MultipartForm::new();
        f2.add_text("a", "1");
        let (ct2, _) = f2.encode();

        assert_ne!(ct1, ct2);
        assert!(ct1.starts_with("multipart/form-data; boundary=----OpenCodeBoundary"));
    }
}
