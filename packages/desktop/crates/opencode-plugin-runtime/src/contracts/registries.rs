//! Open N-to-1 plugin registries (`Contracts.Register`, `Contracts.List`,
//! `Contracts.RegistryChanged`), bounded to `MAX_REGISTRIES`, `MAX_TOTAL_ENTRIES`, and
//! `MAX_ENTRIES_PER_OWNER`. Copy-isolated [`Data`] snapshots are owned by `(plugin, kind, scope, vm)`:
//! `Kind::Window` entries are scoped to their host window (`scope != 0`), while `Kind::App` entries
//! (`scope == 0`) are visible to every window alongside that window's own entries.

use std::cell::{Cell, RefCell};
use std::collections::HashMap;
use std::rc::Rc;

use rune_psychoscript::Data;

use crate::Kind;

const MAX_REGISTRIES: usize = 256;
const MAX_TOTAL_ENTRIES: usize = 1024;
const MAX_ENTRIES_PER_OWNER: usize = 128;

struct Entry {
    id: u64,
    owner: Rc<str>,
    kind: Kind,
    /// `0` for `Kind::App` (process-wide); unique per-window non-zero token for `Kind::Window`.
    scope: u64,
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
    static NEXT_GEN: Cell<u64> = const { Cell::new(1) };
    static REGISTRIES: RefCell<HashMap<String, Bucket>> = RefCell::default();
}

#[inline]
fn bump_gen() -> u64 {
    let g = NEXT_GEN.get();
    NEXT_GEN.set(g.wrapping_add(1).max(1));
    g
}

fn counts(map: &HashMap<String, Bucket>, owner: &str) -> (usize, usize) {
    let mut total = 0usize;
    let mut owned = 0usize;
    for b in map.values() {
        total += b.entries.len();
        owned += b.entries.iter().filter(|e| &*e.owner == owner).count();
    }
    (total, owned)
}

/// Monotonic revision for `registry_id` (0 when absent/empty). Because `NEXT_GEN` never resets,
/// deleting and recreating a registry bucket cannot reuse a prior non-zero stamp.
pub fn generation(registry_id: &str) -> u64 {
    REGISTRIES.with_borrow(|r| r.get(registry_id).map_or(0, |b| b.generation))
}

pub fn register(
    registry_id: &str,
    owner: Rc<str>,
    kind: Kind,
    scope: u64,
    vm: u64,
    item: Data,
) -> Result<u64, String> {
    if registry_id.is_empty() || registry_id.len() > 128 {
        return Err("Contracts.Register: registryId must be 1..=128 bytes".to_owned());
    }
    let scope = match kind {
        Kind::App => 0,
        Kind::Window => scope,
    };
    let entry_id = NEXT_ID.get();
    NEXT_ID.set(entry_id.wrapping_add(1).max(1));
    REGISTRIES.with_borrow_mut(|map| {
        if !map.contains_key(registry_id) && map.len() >= MAX_REGISTRIES {
            return Err(format!("Contracts.Register: registry cap ({MAX_REGISTRIES}) exceeded"));
        }
        let (total, owned) = counts(map, &owner);
        if total >= MAX_TOTAL_ENTRIES {
            return Err(format!("Contracts.Register: total entry cap ({MAX_TOTAL_ENTRIES}) exceeded"));
        }
        if owned >= MAX_ENTRIES_PER_OWNER {
            return Err(format!(
                "Contracts.Register: per-plugin entry cap ({MAX_ENTRIES_PER_OWNER}) exceeded"
            ));
        }
        let bucket = map.entry(registry_id.to_owned()).or_default();
        bucket.entries.push(Entry { id: entry_id, owner, kind, scope, vm, item });
        bucket.generation = bump_gen();
        Ok(entry_id)
    })
}

pub fn unregister(registry_id: &str, owner: &str, kind: Kind, scope: u64, entry_id: u64) -> bool {
    REGISTRIES.with_borrow_mut(|map| {
        let Some(bucket) = map.get_mut(registry_id) else {
            return false;
        };
        let before = bucket.entries.len();
        bucket.entries.retain(|e| {
            !(e.id == entry_id && &*e.owner == owner && e.kind == kind && (kind == Kind::App || e.scope == scope))
        });
        let changed = bucket.entries.len() != before;
        if changed {
            if bucket.entries.is_empty() {
                map.remove(registry_id);
            } else {
                bucket.generation = bump_gen();
            }
        }
        changed
    })
}

/// Lists copy-isolated snapshots visible to `(kind, scope)`: all `Kind::App` entries plus
/// `Kind::Window` entries belonging to `scope`.
pub fn list(registry_id: &str, scope: u64) -> Vec<Data> {
    REGISTRIES.with_borrow(|map| {
        map.get(registry_id)
            .map(|b| {
                b.entries
                    .iter()
                    .filter(|e| e.kind == Kind::App || e.scope == scope)
                    .map(|e| e.item.clone())
                    .collect()
            })
            .unwrap_or_default()
    })
}

/// Withdraws entries owned by `(owner, kind, scope)` whose VM does not equal `keep`.
/// Leaves sibling windows (`e.scope != scope`) untouched.
pub fn withdraw_owner(owner: &str, kind: Kind, scope: u64, keep: Option<u64>) -> bool {
    REGISTRIES.with_borrow_mut(|map| {
        let mut changed = false;
        map.retain(|_, bucket| {
            let before = bucket.entries.len();
            bucket.entries.retain(|e| {
                &*e.owner != owner
                    || e.kind != kind
                    || (kind == Kind::Window && e.scope != scope)
                    || Some(e.vm) == keep
            });
            if bucket.entries.len() != before {
                bucket.generation = bump_gen();
                changed = true;
            }
            !bucket.entries.is_empty()
        });
        changed
    })
}

/// Withdraws entries owned specifically by `(owner, kind, vm)` without affecting sibling VMs.
pub fn withdraw_vm(owner: &str, kind: Kind, vm: u64) -> bool {
    REGISTRIES
        .try_with(|cell| {
            let Ok(mut map) = cell.try_borrow_mut() else {
                return false;
            };
            let mut changed = false;
            map.retain(|_, bucket| {
                let before = bucket.entries.len();
                bucket.entries.retain(|e| !(&*e.owner == owner && e.kind == kind && e.vm == vm));
                if bucket.entries.len() != before {
                    bucket.generation = bump_gen();
                    changed = true;
                }
                !bucket.entries.is_empty()
            });
            changed
        })
        .unwrap_or(false)
}

pub fn any_owned_in_scope(
    owner: &str,
    kind: Kind,
    scope: u64,
    vm: u64,
    mut matches_id: impl FnMut(&str) -> bool,
) -> bool {
    REGISTRIES.with_borrow(|map| {
        map.iter().any(|(id, bucket)| {
            bucket.entries.iter().any(|e| {
                &*e.owner == owner
                    && e.kind == kind
                    && (kind == Kind::App || e.scope == scope)
                    && e.vm == vm
            }) && matches_id(id)
        })
    })
}

/// Approximate retained CPU-heap bytes across the thread-local registry table, counting
/// `REGISTRIES` once per `seen_bytes` set across windows.
pub fn estimated_bytes(seen_bytes: &mut std::collections::HashSet<usize>, data_bytes: fn(&Data) -> usize) -> usize {
    REGISTRIES.with(|cell| {
        if !seen_bytes.insert(std::ptr::from_ref(cell).addr()) {
            return 0;
        }
        let map = cell.borrow();
        let mut total = map
            .capacity()
            .saturating_mul(std::mem::size_of::<String>() + std::mem::size_of::<Bucket>() + 1);
        for (k, b) in map.iter() {
            total = total
                .saturating_add(k.capacity())
                .saturating_add(b.entries.capacity().saturating_mul(std::mem::size_of::<Entry>()));
            for e in &b.entries {
                total = total.saturating_add(data_bytes(&e.item));
            }
        }
        total
    })
}