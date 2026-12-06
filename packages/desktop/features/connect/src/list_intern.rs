//! Structural JSON payload interning for per-location picker catalogs.
//!
//! Identical `/api/{provider,config,model,agent,integration}` arrays arriving for different
//! directories (or unchanged SSE refreshes) share one `Arc<Value>` and a process-wide monotonic
//! `content_id` after verifying both 64-bit hash and exact structural equality (`==`).

use std::collections::hash_map::DefaultHasher;
use std::hash::{Hash, Hasher};
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};

use serde_json::Value;

/// Process-wide monotonic non-zero content identity allocator so two distinct payloads (across
/// locations, servers, or `PickerReads` resets) never collide on `content_id`.
static NEXT_CONTENT_ID: AtomicU64 = AtomicU64::new(1);

fn next_content_id() -> u64 {
    NEXT_CONTENT_ID.fetch_add(1, Ordering::Relaxed)
}

/// Content-addressed JSON array stored in a catalog location slot or active projection.
#[derive(Clone, Debug)]
pub(crate) struct StoredList {
    pub(crate) value: Arc<Value>,
    pub(crate) hash: u64,
    pub(crate) content_id: u64,
}

impl StoredList {
    /// Returns a matching existing `StoredList` from `existing` (reusing its `Arc<Value>` and
    /// `content_id`), or wraps `list` with a fresh globally unique `content_id`.
    pub(crate) fn intern_owned<'a>(
        list: Arc<Value>,
        mut existing: impl Iterator<Item = &'a StoredList>,
    ) -> Self {
        let hash = hash_root(&list);
        if let Some(hit) = existing.find(|s| s.hash == hash && (Arc::ptr_eq(&s.value, &list) || *s.value == *list)) {
            return hit.clone();
        }
        Self { value: list, hash, content_id: next_content_id() }
    }

    /// Like [`Self::intern_owned`], cloning `list` into an `Arc` only on a miss.
    pub(crate) fn intern_ref<'a>(
        list: &Value,
        mut existing: impl Iterator<Item = &'a StoredList>,
    ) -> Self {
        let hash = hash_root(list);
        if let Some(hit) = existing.find(|s| s.hash == hash && *s.value == *list) {
            return hit.clone();
        }
        Self { value: Arc::new(list.clone()), hash, content_id: next_content_id() }
    }
}

fn hash_root(v: &Value) -> u64 {
    let mut h = DefaultHasher::new();
    hash_value(v, &mut h);
    h.finish()
}

fn hash_value(v: &Value, h: &mut DefaultHasher) {
    std::mem::discriminant(v).hash(h);
    match v {
        Value::Null => {}
        Value::Bool(b) => b.hash(h),
        Value::Number(n) => n.hash(h),
        Value::String(s) => s.hash(h),
        Value::Array(items) => {
            items.len().hash(h);
            for item in items {
                hash_value(item, h);
            }
        }
        Value::Object(map) => {
            map.len().hash(h);
            // Order-independent fold so `a == b => hash(a) == hash(b)` even under `preserve_order`.
            let mut acc: u64 = 0;
            for (k, val) in map {
                let mut eh = DefaultHasher::new();
                k.hash(&mut eh);
                hash_value(val, &mut eh);
                acc = acc.wrapping_add(eh.finish());
            }
            acc.hash(h);
        }
    }
}
