//! Post-render memo-version rekeying and payload hashing for [`super::render_opt_lazy_impl`].
//!
//! A surface's recorded `half.reads` vector starts empty on first mount (and after VM adopt or
//! cache prune) and changes whenever a render branch starts or stops reading a `cx::Dep`. Hashing
//! the pre-render `dep_stamp` directly into `rune::memo::memo_with_hash` causes a redundant
//! second render on the next pass whenever `half.reads` changes shape with unchanged inputs.
//! Instead, each active `(plugins_id, vm_id)` owner tracks `surface -> Entry` in a SipHash
//! `HashMap`, mapping `(scope_hash, virtual_row, base_version, dep_stamp)` to a monotonic `u64`
//! memo version and rekeying that entry in place to the post-render `dep_stamp` once a clean,
//! non-verifying, single-instance render finishes.

use std::cell::RefCell;
use std::collections::HashMap;
use std::hash::{DefaultHasher, Hash, Hasher};

use rune_psychoscript::Data;

/// Maximum cached surface entries on the UI thread before evicting the oldest half by touch clock.
const MAX_ENTRIES: usize = 1024;
/// Maximum distinct `(plugins_id, vm_id)` owner buckets before evicting the oldest half.
const MAX_BUCKETS: usize = 256;

/// `(Tracked::id(&app.plugins), vm_id)` matching the owner of one `half.reads` map.
type Owner = (u64, u64);
/// `(scope_hash, virtual_row)` identifying one `MemoCache` nesting slot.
type Scope = (u64, u64);
/// `(stamp_surface_deps, optional settings-page updater progress revision)`.
pub(super) type DepStamp = (u64, Option<u64>);

#[derive(Clone, Copy)]
struct Slot {
    owner: Owner,
    scope: Scope,
    pass: u64,
}

enum Lookup {
    Fallback(u64),
    Hit(u64),
    Miss(u64),
}

/// Active surface memo lookup bound to a single `render_opt_lazy_impl` call.
#[derive(Clone, Copy)]
pub(super) struct Lease {
    slot: Option<Slot>,
    base: u64,
    pub(super) version: u64,
    matched: bool,
}

impl Lease {
    /// True while running inside the same non-verifying `MemoCache` pass that acquired this lease
    /// (false during debug `verify_memo_hit` probes, where `build_scope_pass()` returns `None`).
    pub(super) fn pass_matches(self) -> bool {
        self.slot.is_some_and(|slot| {
            rune::memo::build_scope_pass().is_some_and(|(pass, _, _)| pass == slot.pass)
        })
    }

    /// Stores `(base, dep) -> version` when the initial lookup missed so the built subtree (or
    /// cached error card) stays reusable until inputs change.
    pub(super) fn store_if_missed(self, surface: &str, dep: DepStamp) {
        if !self.matched && let Some(slot) = self.slot {
            CACHE.with_borrow_mut(|c| c.store(slot, surface, self.base, dep, self.version));
        }
    }

    /// Rekeys the slot to the post-render `dep_after` stamp while keeping `version`, matching the
    /// entry just stored in `MemoCache` even when `half.reads` was newly populated or reshaped.
    pub(super) fn rekey(self, surface: &str, prev_dep: DepStamp, dep_after: DepStamp) {
        if (!self.matched || dep_after != prev_dep) && let Some(slot) = self.slot {
            CACHE.with_borrow_mut(|c| c.store(slot, surface, self.base, dep_after, self.version));
        }
    }

    /// Drops any cached stamp for this surface once it permanently fails.
    pub(super) fn remove(self, surface: &str) {
        if let Some(slot) = self.slot {
            CACHE.with_borrow_mut(|c| c.remove(slot, surface));
        }
    }
}

#[derive(Clone, Copy)]
struct Entry {
    scope: Scope,
    pass: u64,
    /// Set when `(owner, surface)` renders more than once in the same `MemoCache` pass, because
    /// all such instances share a single `half.reads` slot keyed solely by `surface`.
    multi_this_pass: bool,
    /// Carries `multi_this_pass` into the next pass so repeated multi-instance surfaces keep
    /// fresh uncached versions and let `half.reads` settle for one pass after dropping back to one.
    multi_prev_pass: bool,
    base: u64,
    dep: DepStamp,
    /// `0` when pending, invalidated, or in fallback mode; `>= 1` when bound to a cached entry.
    version: u64,
    touch: u64,
}

#[derive(Default)]
struct Cache {
    // SipHash `HashMap` (not `FxHashMap`) because `surface` keys are plugin-controlled.
    buckets: HashMap<Owner, HashMap<String, Entry>>,
    total: usize,
    clock: u64,
    version: u64,
}

#[inline]
fn bump(counter: &mut u64) -> u64 {
    *counter = counter.wrapping_add(1).max(1);
    *counter
}

fn touch_cutoff(values: &mut [u64], keep: usize) -> Option<u64> {
    let drop_count = values.len().checked_sub(keep)?;
    (drop_count > 0 && drop_count < values.len()).then(|| *values.select_nth_unstable(drop_count).1)
}

impl Cache {
    fn resolve(&mut self, slot: Slot, surface: &str, base: u64, dep: DepStamp) -> Lookup {
        let touch = bump(&mut self.clock);
        if let Some(entry) = self.buckets.get_mut(&slot.owner).and_then(|m| m.get_mut(surface)) {
            entry.touch = touch;
            if entry.pass == slot.pass {
                entry.multi_this_pass = true;
                entry.version = 0;
                return Lookup::Fallback(bump(&mut self.version));
            }
            entry.multi_prev_pass = entry.multi_this_pass;
            entry.multi_this_pass = false;
            entry.pass = slot.pass;
            if entry.multi_prev_pass {
                entry.scope = slot.scope;
                entry.version = 0;
                return Lookup::Fallback(bump(&mut self.version));
            }
            if entry.version != 0
                && entry.scope == slot.scope
                && entry.base == base
                && entry.dep == dep
            {
                return Lookup::Hit(entry.version);
            }
            entry.scope = slot.scope;
            entry.version = 0;
            return Lookup::Miss(bump(&mut self.version));
        }
        if self.total >= MAX_ENTRIES {
            self.evict_stale_entries();
        }
        if !self.buckets.contains_key(&slot.owner) && self.buckets.len() >= MAX_BUCKETS {
            self.evict_oldest_buckets();
        }
        let pending = Entry {
            scope: slot.scope,
            pass: slot.pass,
            multi_this_pass: false,
            multi_prev_pass: false,
            base: 0,
            dep: (0, None),
            version: 0,
            touch,
        };
        if self
            .buckets
            .entry(slot.owner)
            .or_default()
            .insert(surface.to_owned(), pending)
            .is_none()
        {
            self.total += 1;
        }
        Lookup::Miss(bump(&mut self.version))
    }

    fn store(&mut self, slot: Slot, surface: &str, base: u64, dep: DepStamp, version: u64) {
        if let Some(entry) = self.buckets.get_mut(&slot.owner).and_then(|m| m.get_mut(surface))
            && entry.pass == slot.pass
            && entry.scope == slot.scope
            && !entry.multi_this_pass
            && !entry.multi_prev_pass
        {
            entry.base = base;
            entry.dep = dep;
            entry.version = version;
            entry.touch = bump(&mut self.clock);
        }
    }

    fn remove(&mut self, slot: Slot, surface: &str) {
        let empty = self.buckets.get_mut(&slot.owner).is_some_and(|map| {
            if map.get(surface).is_some_and(|e| e.pass == slot.pass && !e.multi_this_pass)
                && map.remove(surface).is_some()
            {
                self.total = self.total.saturating_sub(1);
            }
            map.is_empty()
        });
        if empty {
            self.buckets.remove(&slot.owner);
        }
    }

    fn evict_stale_entries(&mut self) {
        let keep = self.total / 2;
        if keep == 0 {
            self.buckets.clear();
            self.total = 0;
            return;
        }
        let mut touches = Vec::with_capacity(self.total);
        for map in self.buckets.values() {
            touches.extend(map.values().map(|e| e.touch));
        }
        let Some(cutoff) = touch_cutoff(&mut touches, keep) else {
            return;
        };
        let mut kept = 0usize;
        self.buckets.retain(|_, map| {
            map.retain(|_, e| e.touch >= cutoff);
            kept += map.len();
            !map.is_empty()
        });
        self.total = kept;
        if self.total >= MAX_ENTRIES {
            self.buckets.clear();
            self.total = 0;
        }
    }

    fn evict_oldest_buckets(&mut self) {
        let keep = self.buckets.len() / 2;
        if keep == 0 {
            self.buckets.clear();
            self.total = 0;
            return;
        }
        let mut touches: Vec<u64> = self
            .buckets
            .values()
            .map(|map| map.values().map(|e| e.touch).max().unwrap_or(0))
            .collect();
        let Some(cutoff) = touch_cutoff(&mut touches, keep) else {
            return;
        };
        let mut kept = 0usize;
        self.buckets.retain(|_, map| {
            let newest = map.values().map(|e| e.touch).max().unwrap_or(0);
            let alive = !map.is_empty() && newest >= cutoff;
            if alive {
                kept += map.len();
            }
            alive
        });
        self.total = kept;
        if self.buckets.len() >= MAX_BUCKETS {
            self.buckets.clear();
            self.total = 0;
        }
    }
}

thread_local! {
    static CACHE: RefCell<Cache> = RefCell::new(Cache::default());
}

/// Resolves a memo version for `(plugins_id, vm_id, surface)` in the active non-verifying
/// `MemoCache` scope with zero heap allocation on hits. Returns a fresh monotonic version
/// (`slot: None`) for surfaces rendered more than once in this or the preceding `MemoCache` pass
/// (so contended `half.reads` entries cannot cross-cache across instances), and falls back to
/// hashing `dep` into `h` for `window:` surfaces and calls outside a memo build (including debug
/// verification probes).
pub(super) fn begin(
    is_window: bool,
    plugins_id: u64,
    vm_id: u64,
    surface: &str,
    h: &mut DefaultHasher,
    dep: DepStamp,
) -> Lease {
    let base = h.finish();
    let slot = if is_window {
        None
    } else {
        rune::memo::build_scope_pass().map(|(pass, scope, row)| Slot {
            owner: (plugins_id, vm_id),
            scope: (scope, row),
            pass,
        })
    };
    if let Some(slot) = slot {
        match CACHE.with_borrow_mut(|c| c.resolve(slot, surface, base, dep)) {
            Lookup::Hit(version) => return Lease { slot: Some(slot), base, version, matched: true },
            Lookup::Miss(version) => return Lease { slot: Some(slot), base, version, matched: false },
            Lookup::Fallback(version) => return Lease { slot: None, base, version, matched: false },
        }
    }
    dep.hash(h);
    Lease { slot: None, base, version: h.finish(), matched: false }
}

/// Zero-allocation structural hash of a `Data` payload (replaces `format!("{props:?}")`).
pub(crate) fn hash_data(d: &Data, h: &mut impl Hasher) {
    match d {
        Data::Nil => 0u8.hash(h),
        Data::Bool(b) => (1u8, b).hash(h),
        Data::Integer(i) => (2u8, i).hash(h),
        Data::Number(n) => {
            let bits = if *n == 0.0 {
                0.0f64.to_bits()
            } else if n.is_nan() {
                f64::NAN.to_bits()
            } else {
                n.to_bits()
            };
            (3u8, bits).hash(h);
        }
        Data::String(s) => (4u8, s).hash(h),
        Data::Bytes(b) => (5u8, b).hash(h),
        Data::List(items) => {
            (6u8, items.len()).hash(h);
            for item in items {
                hash_data(item, h);
            }
        }
        Data::Map(fields) => {
            (7u8, fields.len()).hash(h);
            for (k, v) in fields {
                k.hash(h);
                hash_data(v, h);
            }
        }
    }
}
