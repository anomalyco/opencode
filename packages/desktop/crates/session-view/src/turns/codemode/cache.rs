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

/// Retain at most this many call/flag combinations and total estimated bytes so cached
/// `SyntheticTool` payloads and inline `Arc<[u8]>` image attachment handles stay strictly bounded.
const KEPT: usize = 512;
const MAX_BYTES: usize = 4 << 20;
const MAX_ENTRY_BYTES: usize = 1 << 20;

fn parts_weight(parts: &Parts) -> usize {
    let Some(list) = parts else { return 64 };
    list.iter().fold(0usize, |acc, t| {
        // `Attachment::bytes` is an `Arc<[u8]>` owned by the transcript's `Part::Tool`;
        // count only the handle overhead so `> 1 MiB` screenshots stay cached.
        let files: usize = t
            .files
            .iter()
            .map(|f| f.mime.capacity() + f.name.capacity() + std::mem::size_of::<std::sync::Arc<[u8]>>())
            .sum();
        acc.saturating_add(std::mem::size_of::<SyntheticTool>())
            .saturating_add(t.id.capacity())
            .saturating_add(t.name.capacity())
            .saturating_add(t.payload.retained_bytes())
            .saturating_add(files)
    })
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
