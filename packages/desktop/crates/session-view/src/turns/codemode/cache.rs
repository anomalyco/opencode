//! Shared Code Mode normalization, keyed by call identity and O(1) `ToolPayload` metadata hash.

use std::cell::RefCell;
use std::collections::{HashMap, VecDeque};
use std::hash::{Hash, Hasher};
use std::rc::Rc;

use opencode_kit::model::{Attachment, ToolPayload, ToolStatus};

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
    payload_bytes: usize,
    weight: usize,
    parts: Parts,
}

#[derive(Default)]
struct Cache {
    parts: HashMap<OwnedKey, Part>,
    order: VecDeque<OwnedKey>,
    /// Owned heap bytes of cached `SyntheticTool` payloads (excluding cloned `Arc<[u8]>`
    /// attachment buffers already owned and counted by `app.transcripts`).
    total_payload_bytes: usize,
    /// Eviction weight (`payload_bytes + attachment_bytes`) enforcing `MAX_BYTES` across closed or
    /// hibernated tabs so large `Arc<[u8]>` handles do not stay pinned indefinitely.
    total_weight: usize,
}

thread_local! {
    static CACHE: RefCell<Cache> = RefCell::new(Cache::default());
    static REST_REGISTERED: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

const MAINT_KEPT: usize = 32;
const MAINT_MAX_BYTES: usize = 256 << 10;

fn rest_cache() {
    rest_trim(true);
}

pub(crate) fn rest_trim(full_rest: bool) {
    CACHE.with(|cell| {
        let Ok(mut cache) = cell.try_borrow_mut() else { return };
        if full_rest {
            cache.parts.clear();
            cache.parts.shrink_to_fit();
            cache.order.clear();
            cache.order.shrink_to_fit();
            cache.total_payload_bytes = 0;
            cache.total_weight = 0;
            return;
        }
        while cache.parts.len() > MAINT_KEPT
            || (cache.parts.len() > 1 && cache.total_weight > MAINT_MAX_BYTES)
        {
            let Some(old) = cache.order.pop_front() else { break };
            if let Some(removed) = cache.parts.remove(&old) {
                cache.total_payload_bytes = cache.total_payload_bytes.saturating_sub(removed.payload_bytes);
                cache.total_weight = cache.total_weight.saturating_sub(removed.weight);
            }
        }
        if cache.parts.is_empty() {
            cache.parts.shrink_to_fit();
            cache.order.clear();
            cache.order.shrink_to_fit();
        } else {
            if cache.parts.capacity() > cache.parts.len().max(8).saturating_mul(2) {
                let len = cache.parts.len();
                cache.parts.shrink_to(len);
            }
            if cache.order.capacity() > cache.order.len().max(8).saturating_mul(2) {
                let len = cache.order.len();
                cache.order.shrink_to(len);
            }
        }
    });
}

fn ensure_rest_hook() {
    REST_REGISTERED.with(|done| {
        if !done.get() {
            done.set(true);
            rune::register_thread_rest_hook(rest_cache);
        }
    });
}

/// Retain at most this many call/flag combinations and total estimated bytes so cached
/// `SyntheticTool` payloads and inline `Arc<[u8]>` image attachment handles stay strictly bounded.
const KEPT: usize = 512;
const MAX_BYTES: usize = 2 << 20;
const MAX_ENTRY_BYTES: usize = 1 << 20;

/// Approximate UI-thread owned heap bytes retained in the Code Mode flattening TLS cache
/// (excludes cloned `Arc<[u8]>` attachment buffers already counted by `app.transcripts`).
pub(crate) fn cache_bytes() -> usize {
    CACHE.with(|cell| {
        cell.try_borrow().map_or(0, |c| {
            let map_bytes = c.parts.capacity().saturating_mul(std::mem::size_of::<(OwnedKey, Part)>());
            let order_bytes = c.order.capacity().saturating_mul(std::mem::size_of::<OwnedKey>());
            let key_bytes = c
                .parts
                .keys()
                .fold(0usize, |a, k| a.saturating_add(k.0.capacity()))
                .saturating_add(c.order.iter().fold(0usize, |a, k| a.saturating_add(k.0.capacity())));
            c.total_payload_bytes
                .saturating_add(map_bytes)
                .saturating_add(order_bytes)
                .saturating_add(key_bytes)
        })
    })
}

/// Returns `(payload_bytes, attachment_bytes)`, counting each distinct non-empty `Arc<[u8]>` once
/// within the entry. `payload_bytes` tracks owned heap bytes (reported by [`cache_bytes`] and
/// capped per entry at `MAX_ENTRY_BYTES`), while `payload_bytes + attachment_bytes` is the eviction
/// weight enforcing `MAX_BYTES` across closed/hibernated tabs (retaining the newest entry so an
/// oversized inline screenshot does not re-flatten on every frame).
fn parts_weight(parts: &Parts) -> (usize, usize) {
    let Some(list) = parts else { return (64, 0) };
    let mut seen_arcs: Vec<usize> = Vec::new();
    list.iter().fold((0usize, 0usize), |(pay, att), t| {
        let (meta, bytes) = t.files.iter().fold((0usize, 0usize), |(m, b), f| {
            let uniq = if !f.bytes.is_empty() {
                let ptr = f.bytes.as_ptr() as usize;
                if seen_arcs.contains(&ptr) { 0 } else { seen_arcs.push(ptr); f.bytes.len() }
            } else {
                0
            };
            let handle = f.mime.capacity()
                .saturating_add(f.name.capacity())
                .saturating_add(std::mem::size_of::<std::sync::Arc<[u8]>>());
            (m.saturating_add(handle), b.saturating_add(uniq))
        });
        let p = pay
            .saturating_add(std::mem::size_of::<SyntheticTool>())
            .saturating_add(t.id.capacity())
            .saturating_add(t.name.capacity())
            .saturating_add(t.payload.retained_bytes())
            .saturating_add(meta);
        (p, att.saturating_add(bytes))
    })
}

impl Cache {
    fn evict_for(&mut self, incoming_weight: usize, cap: usize, min_keep: usize) {
        while self.parts.len() > min_keep
            && (self.parts.len() >= cap || self.total_weight.saturating_add(incoming_weight) > MAX_BYTES)
        {
            let Some(old) = self.order.pop_front() else { break };
            if let Some(removed) = self.parts.remove(&old) {
                self.total_payload_bytes = self.total_payload_bytes.saturating_sub(removed.payload_bytes);
                self.total_weight = self.total_weight.saturating_sub(removed.weight);
            }
        }
    }
}

pub(in crate::turns) fn flatten(
    id: &str, status: &ToolStatus, payload: &ToolPayload, files: &[Attachment],
    script_diffs: bool, execute_block: bool,
) -> Parts {
    if execute_block || *status == ToolStatus::Pending { return None; }
    let mut h = std::hash::DefaultHasher::new();
    std::mem::discriminant(status).hash(&mut h);
    payload.summary().metadata_hash.hash(&mut h);
    for file in files {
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
        let parts = super::flatten_execute_parts(id, status, payload, files, script_diffs, execute_block)
            .map(|parts| parts.into_iter().map(Rc::new).collect::<Rc<[_]>>());
        let (payload_bytes, attachment_bytes) = parts_weight(&parts);
        let weight = payload_bytes.saturating_add(attachment_bytes);
        if payload_bytes > MAX_ENTRY_BYTES {
            if let Some(old) = cache.parts.remove(&lookup as &dyn KeyRef) {
                cache.total_payload_bytes = cache.total_payload_bytes.saturating_sub(old.payload_bytes);
                cache.total_weight = cache.total_weight.saturating_sub(old.weight);
                cache.order.retain(|k| k.parts() != lookup);
            }
            return parts;
        }
        if let Some(old) = cache.parts.get_mut(&lookup as &dyn KeyRef) {
            cache.total_payload_bytes = cache.total_payload_bytes.saturating_sub(old.payload_bytes);
            cache.total_weight = cache.total_weight.saturating_sub(old.weight);
            old.version = version;
            old.payload_bytes = payload_bytes;
            old.weight = weight;
            old.parts = parts.clone();
            cache.total_payload_bytes = cache.total_payload_bytes.saturating_add(payload_bytes);
            cache.total_weight = cache.total_weight.saturating_add(weight);
            if let Some(pos) = cache.order.iter().position(|k| k.parts() == lookup)
                && let Some(key) = cache.order.remove(pos)
            {
                cache.order.push_back(key);
            }
            if cache.total_weight > MAX_BYTES {
                cache.evict_for(0, KEPT.saturating_add(1), 1);
            }
        } else {
            ensure_rest_hook();
            cache.evict_for(weight, KEPT, 0);
            let key = OwnedKey(id.to_owned(), script_diffs, execute_block);
            cache.order.push_back(key.clone());
            cache.parts.insert(key, Part { version, payload_bytes, weight, parts: parts.clone() });
            cache.total_payload_bytes = cache.total_payload_bytes.saturating_add(payload_bytes);
            cache.total_weight = cache.total_weight.saturating_add(weight);
        }
        parts
    })
}
