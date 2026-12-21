//! Large strings leave a document as content-addressed text chunks, as Desktop's draft store
//! keeps them (`packages/app/src/runtime/persistence/drafts.ts:40-44, 288-297, 518-532`): a
//! string of at least [`TEXT_THRESHOLD`] UTF-16 units becomes `{ "blob": { "kind": "text",
//! "ids": [...] } }`, each id the SHA-256 of a [`TEXT_CHUNK`]-unit piece. Typing after a large
//! paste changes only the last chunk.

#[cfg(not(target_arch = "wasm32"))]
use std::collections::HashSet;

use rune_sha::Sha256;
use serde_json::{Map, Value};

/// `draftTextThreshold`, in UTF-16 code units as JavaScript counts them.
pub const TEXT_THRESHOLD: usize = 16 * 1024;
/// `draftTextChunk`, in UTF-16 code units.
pub const TEXT_CHUNK: usize = 64 * 1024;

/// A blob's id: the lowercase hex SHA-256 of its bytes.
pub fn blob_id(data: &[u8]) -> String {
    hex_sha256(&Sha256::digest(data))
}

fn hex_sha256(digest: &[u8; 32]) -> String {
    let mut out = String::with_capacity(64);
    for &b in digest {
        out.push(char::from(b"0123456789abcdef"[usize::from(b >> 4)]));
        out.push(char::from(b"0123456789abcdef"[usize::from(b & 15)]));
    }
    out
}

/// Byte length of the leading [`TEXT_CHUNK`]-UTF-16-unit piece of `text` on a char boundary.
fn first_piece_len(text: &str) -> usize {
    // Every UTF-16 unit occupies at least one UTF-8 byte.
    if text.len() <= TEXT_CHUNK {
        return text.len();
    }
    let mut units = 0;
    for (at, c) in text.char_indices() {
        if units >= TEXT_CHUNK {
            return at;
        }
        units += c.len_utf16();
    }
    text.len()
}

/// Fixed-size pieces of `text`; a piece never ends between the halves of a surrogate pair
/// (`split`, `drafts.ts:520-532`), which in Rust is a char boundary.
pub fn split(text: &str) -> Vec<&str> {
    // Every piece but the last holds at least `TEXT_CHUNK` UTF-16 units, each at least one byte.
    let mut pieces = Vec::with_capacity(text.len() / TEXT_CHUNK + 1);
    let mut rest = text;
    loop {
        let (piece, tail) = rest.split_at(first_piece_len(rest));
        pieces.push(piece);
        if tail.is_empty() {
            break;
        }
        rest = tail;
    }
    pieces
}

fn utf16_len_at_least(text: &str, n: usize) -> bool {
    // UTF-8 is at most 3 bytes per UTF-16 unit, and at least 1.
    if text.len() < n {
        return false;
    }
    if text.len() >= 3 * n {
        return true;
    }
    text.chars().map(char::len_utf16).sum::<usize>() >= n
}

fn blob_ref(ids: Vec<Value>) -> Value {
    let mut inner = Map::with_capacity(2);
    inner.insert("kind".to_owned(), Value::String("text".to_owned()));
    inner.insert("ids".to_owned(), Value::Array(ids));
    let mut outer = Map::with_capacity(1);
    outer.insert("blob".to_owned(), Value::Object(inner));
    Value::Object(outer)
}

fn encode_str_pieces(text: &str, chunks: &mut Vec<(String, Vec<u8>)>) -> Vec<Value> {
    let mut ids = Vec::with_capacity(text.len() / TEXT_CHUNK + 1);
    let mut rest = text;
    loop {
        let (piece, tail) = rest.split_at(first_piece_len(rest));
        let id = blob_id(piece.as_bytes());
        if !chunks.iter().any(|(c, _)| *c == id) {
            chunks.push((id.clone(), piece.as_bytes().to_vec()));
        }
        ids.push(Value::String(id));
        if tail.is_empty() {
            break;
        }
        rest = tail;
    }
    ids
}

/// `value` with every long string externalized; `chunks` receives each new chunk's id and bytes.
pub fn encode(value: &Value, chunks: &mut Vec<(String, Vec<u8>)>) -> Value {
    match value {
        Value::String(s) if utf16_len_at_least(s, TEXT_THRESHOLD) => blob_ref(encode_str_pieces(s, chunks)),
        Value::Array(items) => Value::Array(items.iter().map(|v| encode(v, chunks)).collect()),
        Value::Object(map) => Value::Object(map.iter().map(|(k, v)| (k.clone(), encode(v, chunks))).collect::<Map<_, _>>()),
        other => other.clone(),
    }
}

/// Externalizes every long string in `value` in place without cloning untouched subtrees, keys,
/// or containers; `chunks` receives each new chunk's id and bytes, moving single-chunk string
/// buffers without copying. Returns `true` when at least one string was externalized.
pub fn encode_in_place(value: &mut Value, chunks: &mut Vec<(String, Vec<u8>)>) -> bool {
    match value {
        Value::String(s) if utf16_len_at_least(s, TEXT_THRESHOLD) => {
            let ids = if first_piece_len(s) == s.len() {
                let id = blob_id(s.as_bytes());
                if !chunks.iter().any(|(c, _)| *c == id) {
                    chunks.push((id.clone(), std::mem::take(s).into_bytes()));
                }
                vec![Value::String(id)]
            } else {
                encode_str_pieces(s, chunks)
            };
            *value = blob_ref(ids);
            true
        }
        Value::Array(items) => {
            let mut changed = false;
            for item in items {
                if encode_in_place(item, chunks) {
                    changed = true;
                }
            }
            changed
        }
        Value::Object(map) => {
            let mut changed = false;
            for v in map.values_mut() {
                if encode_in_place(v, chunks) {
                    changed = true;
                }
            }
            changed
        }
        _ => false,
    }
}

/// Externalizes every long string in `value` in place, streaming each distinct chunk's `(id, bytes)`
/// slice to `on_chunk` without allocating intermediate `Vec<u8>` buffers or cloning untouched
/// subtrees. Returns `Ok(true)` when at least one string was externalized.
#[cfg(not(target_arch = "wasm32"))]
pub(crate) fn try_encode_in_place<E>(
    value: &mut Value,
    on_chunk: &mut impl FnMut(&str, &[u8]) -> Result<(), E>,
) -> Result<bool, E> {
    let mut seen = HashSet::new();
    try_encode_node(value, &mut seen, on_chunk)
}

#[cfg(not(target_arch = "wasm32"))]
fn try_encode_node<E, F: FnMut(&str, &[u8]) -> Result<(), E>>(
    value: &mut Value,
    seen: &mut HashSet<[u8; 32]>,
    on_chunk: &mut F,
) -> Result<bool, E> {
    match value {
        Value::String(s) if utf16_len_at_least(s, TEXT_THRESHOLD) => {
            let mut ids = Vec::with_capacity(s.len() / TEXT_CHUNK + 1);
            let mut rest = s.as_str();
            loop {
                let (piece, tail) = rest.split_at(first_piece_len(rest));
                let digest = Sha256::digest(piece.as_bytes());
                let id = hex_sha256(&digest);
                if seen.insert(digest) {
                    on_chunk(&id, piece.as_bytes())?;
                }
                ids.push(Value::String(id));
                if tail.is_empty() {
                    break;
                }
                rest = tail;
            }
            *value = blob_ref(ids);
            Ok(true)
        }
        Value::Array(items) => {
            let mut changed = false;
            for item in items {
                if try_encode_node(item, seen, on_chunk)? {
                    changed = true;
                }
            }
            Ok(changed)
        }
        Value::Object(map) => {
            let mut changed = false;
            for v in map.values_mut() {
                if try_encode_node(v, seen, on_chunk)? {
                    changed = true;
                }
            }
            Ok(changed)
        }
        _ => Ok(false),
    }
}

/// The text chunk ids `value` references, in order.
pub fn text_refs(value: &Value, out: &mut Vec<String>) {
    match value {
        Value::Object(map) => {
            if let Some(ids) = text_chunk_ids(value) {
                out.extend(ids.map(str::to_owned));
                return;
            }
            map.values().for_each(|v| text_refs(v, out));
        }
        Value::Array(items) => items.iter().for_each(|v| text_refs(v, out)),
        _ => {}
    }
}

pub(crate) fn text_chunk_array(value: &Value) -> Option<&[Value]> {
    let blob = value.as_object().filter(|m| m.len() == 1)?.get("blob")?;
    (blob["kind"] == "text").then_some(())?;
    Some(blob["ids"].as_array()?.as_slice())
}

fn text_chunk_ids(value: &Value) -> Option<impl Iterator<Item = &str>> {
    Some(text_chunk_array(value)?.iter().filter_map(Value::as_str))
}

/// The inverse of [`encode`]: `chunk` gives a chunk's text; a missing chunk loses that text but
/// keeps the rest of the document (`loadChunk`, `drafts.ts:271-279`).
pub fn decode(value: &Value, chunk: &mut dyn FnMut(&str) -> Option<String>) -> Value {
    if let Some(ids) = text_chunk_ids(value) {
        return Value::String(ids.map(|id| chunk(id).unwrap_or_default()).collect());
    }
    match value {
        Value::Array(items) => Value::Array(items.iter().map(|v| decode(v, chunk)).collect()),
        Value::Object(map) => Value::Object(map.iter().map(|(k, v)| (k.clone(), decode(v, chunk))).collect()),
        other => other.clone(),
    }
}

/// Reconstructs every chunked text reference in `value` in place without cloning untouched
/// subtrees, keys, or containers; a missing chunk loses that text.
pub fn decode_in_place(value: &mut Value, chunk: &mut dyn FnMut(&str) -> Option<String>) {
    if let Some(ids) = text_chunk_array(value) {
        let mut joined = String::new();
        for id in ids.iter().filter_map(Value::as_str) {
            if let Some(piece) = chunk(id) {
                if joined.is_empty() {
                    joined = piece;
                } else {
                    joined.push_str(&piece);
                }
            }
        }
        *value = Value::String(joined);
        return;
    }
    match value {
        Value::Array(items) => {
            for item in items {
                decode_in_place(item, chunk);
            }
        }
        Value::Object(map) => {
            for v in map.values_mut() {
                decode_in_place(v, chunk);
            }
        }
        _ => {}
    }
}
