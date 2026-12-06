//! Shared Code Mode normalization, keyed by call identity and semantic part revision.
//! The revision includes every input read by flattening, not just status/call count: edits to
//! an existing call, errors, files, images and reuse of an ID must all replace the result.
//! Turn projection skips unchanged prefixes before reaching this cache.

use std::cell::RefCell;
use std::collections::{HashMap, VecDeque};
use std::hash::{Hash, Hasher};
use std::rc::Rc;

use opencode_kit::model::{Attachment, ToolStatus};
use serde_json::Value;

use super::SyntheticTool;

#[derive(Clone)]
struct OwnedKey(String, bool, bool);

trait KeyRef {
    fn parts(&self) -> (&str, bool, bool);
}

impl KeyRef for OwnedKey {
    fn parts(&self) -> (&str, bool, bool) { (&self.0, self.1, self.2) }
}

impl KeyRef for (&str, bool, bool) {
    fn parts(&self) -> (&str, bool, bool) { *self }
}

impl PartialEq for OwnedKey {
    fn eq(&self, other: &Self) -> bool { self.parts() == other.parts() }
}

impl Eq for OwnedKey {}

impl Hash for OwnedKey {
    fn hash<H: Hasher>(&self, state: &mut H) { self.parts().hash(state); }
}

impl<'a> std::borrow::Borrow<dyn KeyRef + 'a> for OwnedKey {
    fn borrow(&self) -> &(dyn KeyRef + 'a) { self }
}

impl PartialEq for dyn KeyRef + '_ {
    fn eq(&self, other: &Self) -> bool { self.parts() == other.parts() }
}

impl Eq for dyn KeyRef + '_ {}

impl Hash for dyn KeyRef + '_ {
    fn hash<H: Hasher>(&self, state: &mut H) { self.parts().hash(state); }
}

type Parts = Option<Rc<[Rc<SyntheticTool>]>>;

struct Part {
    version: u64,
    weight: usize,
    parts: Parts,
}

#[derive(Default)]
struct Cache {
    parts: HashMap<OwnedKey, Part>,
    order: VecDeque<OwnedKey>,
    total_bytes: usize,
}

thread_local! {
    static CACHE: RefCell<Cache> = RefCell::new(Cache::default());
}

/// Retain at most this many call/flag combinations and total estimated bytes so cloned
/// `SyntheticTool` JSON trees and inline `Arc<[u8]>` image attachments stay strictly bounded.
const KEPT: usize = 512;
const MAX_BYTES: usize = 4 << 20;
const MAX_ENTRY_BYTES: usize = 1 << 20;

fn json_bytes(v: &Value) -> usize {
    std::mem::size_of::<Value>() + match v {
        Value::Null | Value::Bool(_) | Value::Number(_) => 0,
        Value::String(s) => s.capacity(),
        Value::Array(a) => a.iter().map(json_bytes).sum::<usize>(),
        Value::Object(m) => m.iter().map(|(k, v)| k.capacity() + 24 + json_bytes(v)).sum::<usize>(),
    }
}

fn parts_weight(parts: &Parts) -> usize {
    let Some(list) = parts else { return 64 };
    list.iter().map(|t| {
        std::mem::size_of::<SyntheticTool>()
            + t.id.capacity()
            + t.name.capacity()
            + json_bytes(&t.input)
            + json_bytes(&t.metadata)
            // `Attachment::bytes` is an `Arc<[u8]>` owned by the transcript's `Part::Tool`;
            // count only the handle overhead so `> 1 MiB` screenshots stay cached.
            + t.files.iter().map(|f| f.mime.capacity() + f.name.capacity() + std::mem::size_of::<std::sync::Arc<[u8]>>()).sum::<usize>()
    }).sum()
}

impl Cache {
    fn evict_for(&mut self, incoming: usize, cap: usize) {
        while self.parts.len() >= cap || self.total_bytes.saturating_add(incoming) > MAX_BYTES {
            let Some(old) = self.order.pop_front() else { break };
            if let Some(removed) = self.parts.remove(&old) {
                self.total_bytes = self.total_bytes.saturating_sub(removed.weight);
            }
        }
    }
}

pub(in crate::turns) fn flatten(
    id: &str, status: &ToolStatus, metadata: &Value, files: &[Attachment],
    script_diffs: bool, execute_block: bool,
) -> Parts {
    if execute_block || *status == ToolStatus::Pending { return None; }
    let mut h = rustc_hash::FxHasher::default();
    std::mem::discriminant(status).hash(&mut h);
    hash_json(metadata, &mut h);
    for file in files {
        // When `media` is `Some`, it is already a content hash; for inline bytes, cached
        // `SyntheticTool` entries retain cloned `Arc<[u8]>` handles so allocation addresses
        // cannot be reused (no ABA) while the cache entry stays alive.
        let inline = file.media.is_none().then(|| (file.bytes.as_ptr() as usize, file.bytes.len()));
        (&file.mime, &file.name, &file.media, inline).hash(&mut h);
    }
    let version = h.finish();
    let lookup = (id, script_diffs, execute_block);
    CACHE.with_borrow_mut(|cache| {
        if let Some(part) = cache.parts.get(&lookup as &dyn KeyRef)
            && part.version == version
        {
            return part.parts.clone();
        }
        let parts = super::flatten_execute_parts(id, status, metadata, files, script_diffs, execute_block)
            .map(|parts| parts.into_iter().map(Rc::new).collect::<Rc<[_]>>());
        let weight = parts_weight(&parts);
        if weight > MAX_ENTRY_BYTES {
            if let Some(old) = cache.parts.remove(&lookup as &dyn KeyRef) {
                cache.total_bytes = cache.total_bytes.saturating_sub(old.weight);
                cache.order.retain(|k| k.parts() != lookup);
            }
            return parts;
        }
        if let Some(old) = cache.parts.get_mut(&lookup as &dyn KeyRef) {
            cache.total_bytes = cache.total_bytes.saturating_sub(old.weight);
            old.version = version;
            old.weight = weight;
            old.parts = parts.clone();
            cache.total_bytes = cache.total_bytes.saturating_add(weight);
            if let Some(pos) = cache.order.iter().position(|k| k.parts() == lookup)
                && let Some(key) = cache.order.remove(pos)
            {
                cache.order.push_back(key);
            }
            if cache.total_bytes > MAX_BYTES {
                cache.evict_for(0, KEPT.saturating_add(1));
            }
        } else {
            cache.evict_for(weight, KEPT);
            let key = OwnedKey(id.to_owned(), script_diffs, execute_block);
            cache.order.push_back(key.clone());
            cache.parts.insert(key, Part { version, weight, parts: parts.clone() });
            cache.total_bytes = cache.total_bytes.saturating_add(weight);
        }
        parts
    })
}

/// An allocation-free semantic revision. Object insertion order may cause a harmless cache
/// miss after a refetch; unlike Value::hash, this never sorts/clones every object's keys.
pub(crate) fn hash_json(value: &Value, h: &mut impl Hasher) {
    std::mem::discriminant(value).hash(h);
    match value {
        Value::Null => {}
        Value::Bool(v) => v.hash(h),
        Value::Number(v) => {
            if let Some(i) = v.as_i64() {
                (0u8, i).hash(h);
            } else if let Some(u) = v.as_u64() {
                (1u8, u).hash(h);
            } else if let Some(f) = v.as_f64() {
                (2u8, f.to_bits()).hash(h);
            }
        }
        Value::String(v) => v.hash(h),
        Value::Array(v) => {
            v.len().hash(h);
            for v in v { hash_json(v, h); }
        }
        Value::Object(v) => {
            v.len().hash(h);
            for (key, v) in v { key.hash(h); hash_json(v, h); }
        }
    }
}