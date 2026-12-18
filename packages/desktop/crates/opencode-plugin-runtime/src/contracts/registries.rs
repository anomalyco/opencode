//! Open N-to-1 plugin registries (`Contracts.Register`, `Contracts.List`,
//! `Contracts.RegistryChanged`), bounded to `MAX_REGISTRIES` and `MAX_TOTAL_ENTRIES`.
//! Deep-frozen [`Data`] snapshots are owned by `(plugin, kind, vm)` and automatically
//! withdrawn on `Contribution.Withdraw()`, hot-reload, or VM reap.

use std::cell::{Cell, RefCell};
use std::collections::HashMap;
use std::rc::Rc;

use rune_psychoscript::Data;

use crate::Kind;

const MAX_REGISTRIES: usize = 256;
const MAX_TOTAL_ENTRIES: usize = 1024;

struct Entry {
    id: u64,
    owner: Rc<str>,
    kind: Kind,
    vm: u64,
    item: Data,
}

#[derive(Default)]
struct Bucket {
    generation: u64,
    entries: Vec<Entry>,
}

thread_local! {
    static NEXT_ID: Cell<u64> = const { Cell::new(1) };
    static REGISTRIES: RefCell<HashMap<String, Bucket>> = RefCell::default();
}

fn total_entries(map: &HashMap<String, Bucket>) -> usize {
    map.values().map(|b| b.entries.len()).sum()
}

pub fn generation(registry_id: &str) -> u64 {
    REGISTRIES.with_borrow(|r| r.get(registry_id).map_or(0, |b| b.generation))
}

pub fn register(registry_id: &str, owner: Rc<str>, kind: Kind, vm: u64, item: Data) -> Result<u64, String> {
    if registry_id.is_empty() || registry_id.len() > 128 {
        return Err("Contracts.Register: registryId must be 1..=128 bytes".to_owned());
    }
    let entry_id = NEXT_ID.get();
    NEXT_ID.set(entry_id.wrapping_add(1).max(1));
    REGISTRIES.with_borrow_mut(|map| {
        if !map.contains_key(registry_id) && map.len() >= MAX_REGISTRIES {
            return Err(format!("Contracts.Register: registry cap ({MAX_REGISTRIES}) exceeded"));
        }
        if total_entries(map) >= MAX_TOTAL_ENTRIES {
            return Err(format!("Contracts.Register: total entry cap ({MAX_TOTAL_ENTRIES}) exceeded"));
        }
        let bucket = map.entry(registry_id.to_owned()).or_default();
        bucket.entries.push(Entry { id: entry_id, owner, kind, vm, item });
        bucket.generation = bucket.generation.wrapping_add(1).max(1);
        Ok(entry_id)
    })
}

pub fn unregister(registry_id: &str, owner: &str, kind: Kind, entry_id: u64) -> bool {
    REGISTRIES.with_borrow_mut(|map| {
        let Some(bucket) = map.get_mut(registry_id) else {
            return false;
        };
        let before = bucket.entries.len();
        bucket.entries.retain(|e| !(e.id == entry_id && &*e.owner == owner && e.kind == kind));
        let changed = bucket.entries.len() != before;
        if changed {
            bucket.generation = bucket.generation.wrapping_add(1).max(1);
        }
        changed
    })
}

pub fn list(registry_id: &str) -> Vec<Data> {
    REGISTRIES.with_borrow(|map| {
        map.get(registry_id)
            .map(|b| b.entries.iter().map(|e| e.item.clone()).collect())
            .unwrap_or_default()
    })
}

pub fn withdraw_owner(owner: &str, kind: Kind, keep: Option<u64>) -> bool {
    REGISTRIES.with_borrow_mut(|map| {
        let mut changed = false;
        for bucket in map.values_mut() {
            let before = bucket.entries.len();
            bucket.entries.retain(|e| &*e.owner != owner || e.kind != kind || Some(e.vm) == keep);
            if bucket.entries.len() != before {
                bucket.generation = bucket.generation.wrapping_add(1).max(1);
                changed = true;
            }
        }
        changed
    })
}

pub fn withdraw_vm(owner: &str, kind: Kind, vm: u64) -> bool {
    REGISTRIES.with_borrow_mut(|map| {
        let mut changed = false;
        for bucket in map.values_mut() {
            let before = bucket.entries.len();
            bucket.entries.retain(|e| !(&*e.owner == owner && e.kind == kind && e.vm == vm));
            if bucket.entries.len() != before {
                bucket.generation = bucket.generation.wrapping_add(1).max(1);
                changed = true;
            }
        }
        changed
    })
}

pub fn owns_any_from_vm(owner: &str, kind: Kind, vm: u64) -> bool {
    REGISTRIES.with_borrow(|map| {
        map.values()
            .any(|b| b.entries.iter().any(|e| &*e.owner == owner && e.kind == kind && e.vm == vm))
    })
}