use std::collections::HashSet;
use std::hash::{Hash, Hasher};
use std::sync::Arc;

use serde_json::Value;

use super::hash_str;
use super::table::WeakInterner;
use crate::model::tool::{COLD_STR_MIN_BYTES, ColdStr};

const META_INTERN_CAP: usize = 256;
/// Minimum canonical JSON byte length before compressing [`InternedMeta`] via [`ColdStr`].
const META_COMPRESS_MIN_BYTES: usize = COLD_STR_MIN_BYTES;
// Matches serde_json's default recursion limit.
const CANONICAL_MAX_DEPTH: usize = 128;

static META_INTERNER: WeakInterner<InternedMeta, META_INTERN_CAP> = WeakInterner::new();

pub(super) fn prune() {
    META_INTERNER.prune();
}

pub(super) fn table_bytes() -> usize {
    META_INTERNER.table_bytes()
}

#[derive(Debug)]
struct InternedMeta {
    hash: u64,
    body: ColdStr,
}

/// Interned optional JSON metadata for [`crate::model::SessionInfo`].
///
/// Normalizes `Value::Null` and empty objects (`{}`) to `None` and stores canonical compact UTF-8
/// JSON inside `Option<Arc<InternedMeta>>` (`8 B` thin pointer inline), compressing payloads
/// `>= 512 B` via [`ColdStr`] (`zstd -1` native / `flate2` `wasm32`), avoiding `serde_json`'s
/// `72 B` `Value` + `IndexMap` allocation and sharing identical metadata across parent sessions
/// and all copied subagent children.
#[derive(Clone, Debug, Default)]
pub struct SessionMetadata(Option<Arc<InternedMeta>>);

impl SessionMetadata {
    pub const EMPTY: Self = Self(None);

    /// Wraps `value`, storing `None` for `Value::Null` and empty objects (`{}`).
    pub fn from_value(value: Value) -> Self {
        Self::from_ref(&value)
    }

    /// Interns `value` as compact canonical JSON only when it is neither `Value::Null` nor `{}`.
    pub fn from_ref(value: &Value) -> Self {
        if Self::is_empty_value(value) {
            return Self(None);
        }
        let Some(json) = serialize_canonical(value) else {
            return Self(None);
        };
        Self::intern_canonical(&json)
    }

    /// Interns a lone-surrogate-sanitized raw JSON slice (from streaming wire decoding) without
    /// constructing an intermediate `Value` when it is `null` or `{}`, propagating parse errors
    /// (such as out-of-range numbers) to match `Value` decoding.
    pub(crate) fn try_from_raw_json(raw: &str) -> Result<Self, serde_json::Error> {
        let trimmed = raw.trim();
        if trimmed.is_empty() || trimmed == "null" {
            return Ok(Self(None));
        }
        if let Some(inner) = trimmed.strip_prefix('{').and_then(|s| s.strip_suffix('}'))
            && inner.trim().is_empty()
        {
            return Ok(Self(None));
        }
        let value = serde_json::from_str::<Value>(trimmed)?;
        Ok(Self::from_ref(&value))
    }

    fn intern_canonical(json: &str) -> Self {
        let hash = hash_str(json);
        // Check live candidates outside `META_INTERNER` so compressed entries never decompress
        // while holding the interner mutex.
        let (first, extra) = META_INTERNER.candidates(hash);
        let matches_json = |m: &InternedMeta| -> bool {
            m.hash == hash && m.body.raw_len() == json.len() && &*m.body.as_cow() == json
        };
        if let Some(arc) = first {
            if matches_json(&arc) {
                return Self(Some(arc));
            }
            for cand in extra {
                if matches_json(&cand) {
                    return Self(Some(cand));
                }
            }
        }
        // Compress outside the interner mutex before inserting.
        let body = ColdStr::from_str_min_len(json, META_COMPRESS_MIN_BYTES);
        let new_arc = Arc::new(InternedMeta { hash, body });
        let arc = META_INTERNER.insert_premade(hash, new_arc, |existing, candidate| {
            existing.hash == candidate.hash
                && existing.body.raw_len() == candidate.body.raw_len()
                && existing.body.eq_encoded(&candidate.body)
        });
        Self(Some(arc))
    }

    fn is_empty_value(value: &Value) -> bool {
        matches!(value, Value::Null) || value.as_object().is_some_and(serde_json::Map::is_empty)
    }

    /// Materializes an owned `Value` (`Value::Null` when absent).
    pub fn to_value(&self) -> Value {
        self.0
            .as_deref()
            .and_then(|m| serde_json::from_str(&m.body.as_cow()).ok())
            .unwrap_or(Value::Null)
    }

    /// True when no metadata is stored (`Null` or empty `{}`).
    pub const fn is_empty(&self) -> bool {
        self.0.is_none()
    }

    /// Heap bytes owned by this metadata entry, counted once per unique `Arc` address in `seen`.
    pub fn heap_bytes(&self, seen: &mut HashSet<usize>) -> usize {
        let Some(m) = &self.0 else {
            return 0;
        };
        if seen.insert(Arc::as_ptr(m).addr()) {
            size_of::<InternedMeta>().saturating_add(m.body.resident_bytes_dedup(seen))
        } else {
            0
        }
    }
}

impl PartialEq for SessionMetadata {
    fn eq(&self, other: &Self) -> bool {
        match (&self.0, &other.0) {
            (None, None) => true,
            (Some(a), Some(b)) => {
                Arc::ptr_eq(a, b)
                    || (a.hash == b.hash
                        && a.body.raw_len() == b.body.raw_len()
                        && a.body == b.body)
            }
            _ => false,
        }
    }
}

impl Eq for SessionMetadata {}

impl Hash for SessionMetadata {
    fn hash<H: Hasher>(&self, state: &mut H) {
        self.0.as_deref().map(|m| (m.body.raw_len(), m.hash)).hash(state);
    }
}

fn is_neg_zero(n: &serde_json::Number) -> bool {
    n.is_f64() && n.as_f64().is_some_and(|f| f == 0.0 && f.is_sign_negative())
}

fn is_canonical_order(v: &Value, depth: usize) -> bool {
    if depth >= CANONICAL_MAX_DEPTH {
        return true;
    }
    match v {
        Value::Array(items) => items.iter().all(|item| is_canonical_order(item, depth + 1)),
        Value::Object(map) => {
            let mut prev: Option<&str> = None;
            for (k, val) in map {
                if let Some(p) = prev
                    && p > k.as_str()
                {
                    return false;
                }
                if !is_canonical_order(val, depth + 1) {
                    return false;
                }
                prev = Some(k.as_str());
            }
            true
        }
        Value::Number(n) => !is_neg_zero(n),
        Value::Null | Value::Bool(_) | Value::String(_) => true,
    }
}

fn write_canonical(v: &Value, out: &mut Vec<u8>, depth: usize) -> serde_json::Result<()> {
    if depth >= CANONICAL_MAX_DEPTH {
        return serde_json::to_writer(out, v);
    }
    match v {
        Value::Null => out.extend_from_slice(b"null"),
        Value::Bool(b) => out.extend_from_slice(if *b { b"true" } else { b"false" }),
        Value::Number(n) => {
            if is_neg_zero(n) {
                out.extend_from_slice(b"0.0");
            } else {
                serde_json::to_writer(&mut *out, n)?;
            }
        }
        Value::String(s) => serde_json::to_writer(&mut *out, s)?,
        Value::Array(items) => {
            out.push(b'[');
            for (i, item) in items.iter().enumerate() {
                if i > 0 {
                    out.push(b',');
                }
                write_canonical(item, out, depth + 1)?;
            }
            out.push(b']');
        }
        Value::Object(map) => {
            out.push(b'{');
            let mut entries: Vec<(&str, &Value)> =
                map.iter().map(|(k, val)| (k.as_str(), val)).collect();
            entries.sort_unstable_by(|a, b| a.0.cmp(b.0));
            for (i, (k, val)) in entries.into_iter().enumerate() {
                if i > 0 {
                    out.push(b',');
                }
                serde_json::to_writer(&mut *out, k)?;
                out.push(b':');
                write_canonical(val, out, depth + 1)?;
            }
            out.push(b'}');
        }
    }
    Ok(())
}

fn serialize_canonical(v: &Value) -> Option<String> {
    if is_canonical_order(v, 0) {
        return serde_json::to_string(v).ok();
    }
    let mut out = Vec::with_capacity(128);
    write_canonical(v, &mut out, 0).ok()?;
    String::from_utf8(out).ok()
}
#[cfg(target_pointer_width = "64")]
const _: () = assert!(size_of::<InternedMeta>() <= 32);
