//! O(1) hash-indexed weak-reference intern table.
//!
//! Retains live (`strong_count() > 0`) interned values up to [`MAX_LIVE_ENTRIES`] weak slots
//! without fixed-slot round-robin eviction thrash. Sweeps dead weak slots when `len == capacity`
//! (shrinking with hysteresis when `>= 25%` are dead, or reserving headroom to keep churn
//! amortized O(1)), throttles re-sweeps when saturated at [`MAX_LIVE_ENTRIES`] so rejected
//! misses stay O(1), and trims on explicit [`WeakInterner::prune`] sweeps (called by memory
//! reclaim).

use std::collections::HashMap;
use std::mem;
use std::sync::{Arc, Mutex, PoisonError, Weak};

/// Hard ceiling on live weak slots per table so adversarial or pathological inputs cannot grow
/// weak-table backing memory without bound.
const MAX_LIVE_ENTRIES: usize = 65_536;

/// Re-sweep cadence while saturated at [`MAX_LIVE_ENTRIES`] so rejected misses bypass admission
/// in O(1) instead of re-scanning the full table on every miss.
const SATURATED_RESWEEP_STRIDE: u16 = 256;

enum Bucket<T> {
    One(Weak<T>),
    // Boxed so `Bucket<T>` stays 16 B inline (rare 64-bit hash collision chain).
    #[allow(clippy::box_collection)]
    Many(Box<Vec<Weak<T>>>),
}

struct InternTable<T> {
    /// Lazily initialized so `WeakInterner::new()` is `const fn` and empty interners hold `0 B`.
    map: Option<HashMap<u64, Bucket<T>>>,
    /// Total weak slots stored across all `Bucket::One` and `Bucket::Many` entries.
    entries: usize,
    /// Saturated misses since the last sweep at [`MAX_LIVE_ENTRIES`].
    saturated_misses: u16,
}

impl<T> InternTable<T> {
    const fn new() -> Self {
        Self {
            map: None,
            entries: 0,
            saturated_misses: 0,
        }
    }
}

pub(super) struct WeakInterner<T> {
    table: Mutex<InternTable<T>>,
}

impl<T> WeakInterner<T> {
    pub(super) const fn new() -> Self {
        Self {
            table: Mutex::new(InternTable::new()),
        }
    }

    pub(super) fn get_or_insert<V>(
        &self,
        hash: u64,
        value: V,
        matches: impl Fn(&T, &V) -> bool,
        make: impl FnOnce(V) -> T,
    ) -> Arc<T> {
        // Declared before the mutex guard so any non-matching upgraded `Arc<T>` drops strictly
        // after the lock is released (zero heap allocation unless a hash collision occurs).
        let mut deferred: Vec<Arc<T>> = Vec::new();
        let out = 'lookup: {
            let mut table = self.table.lock().unwrap_or_else(PoisonError::into_inner);
            if let Some(bucket) = table.map.as_mut().and_then(|map| map.get_mut(&hash)) {
                match bucket {
                    Bucket::One(weak) => {
                        if let Some(arc) = weak.upgrade() {
                            if matches(&arc, &value) {
                                break 'lookup arc;
                            }
                            deferred.push(arc);
                        } else {
                            let new_arc = Arc::new(make(value));
                            *weak = Arc::downgrade(&new_arc);
                            break 'lookup new_arc;
                        }
                    }
                    Bucket::Many(slots) => {
                        let mut first_dead: Option<usize> = None;
                        for (i, weak) in slots.iter().enumerate() {
                            if let Some(arc) = weak.upgrade() {
                                if matches(&arc, &value) {
                                    break 'lookup arc;
                                }
                                deferred.push(arc);
                            } else if first_dead.is_none() {
                                first_dead = Some(i);
                            }
                        }
                        if let Some(i) = first_dead {
                            let new_arc = Arc::new(make(value));
                            slots[i] = Arc::downgrade(&new_arc);
                            break 'lookup new_arc;
                        }
                    }
                }
            }
            let new_arc = Arc::new(make(value));
            Self::store_new_weak(&mut table, hash, Arc::downgrade(&new_arc));
            new_arc
        };
        drop(deferred);
        out
    }

    /// Collects live candidates sharing `hash` under the lock without running comparisons
    /// (zero heap allocation on the common 0- or 1-candidate case).
    pub(super) fn candidates(&self, hash: u64) -> (Option<Arc<T>>, Vec<Arc<T>>) {
        let table = self.table.lock().unwrap_or_else(PoisonError::into_inner);
        let Some(bucket) = table.map.as_ref().and_then(|map| map.get(&hash)) else {
            return (None, Vec::new());
        };
        match bucket {
            Bucket::One(weak) => (weak.upgrade(), Vec::new()),
            Bucket::Many(slots) => {
                let mut first: Option<Arc<T>> = None;
                let mut extra: Vec<Arc<T>> = Vec::new();
                for weak in slots.iter() {
                    if let Some(arc) = weak.upgrade() {
                        if first.is_none() {
                            first = Some(arc);
                        } else {
                            extra.push(arc);
                        }
                    }
                }
                (first, extra)
            }
        }
    }

    /// Inserts a pre-built `Arc<T>`, returning an already-interned match when `matches` succeeds
    /// under the lock (caller guarantees `matches` never compresses or decompresses).
    pub(super) fn insert_premade(
        &self,
        hash: u64,
        arc: Arc<T>,
        matches: impl Fn(&T, &T) -> bool,
    ) -> Arc<T> {
        let mut deferred: Vec<Arc<T>> = Vec::new();
        let existing = 'lookup: {
            let mut table = self.table.lock().unwrap_or_else(PoisonError::into_inner);
            if let Some(bucket) = table.map.as_mut().and_then(|map| map.get_mut(&hash)) {
                match bucket {
                    Bucket::One(weak) => {
                        if let Some(existing) = weak.upgrade() {
                            if matches(&existing, &arc) {
                                break 'lookup Some(existing);
                            }
                            deferred.push(existing);
                        } else {
                            *weak = Arc::downgrade(&arc);
                            break 'lookup None;
                        }
                    }
                    Bucket::Many(slots) => {
                        let mut first_dead: Option<usize> = None;
                        for (i, weak) in slots.iter().enumerate() {
                            if let Some(existing) = weak.upgrade() {
                                if matches(&existing, &arc) {
                                    break 'lookup Some(existing);
                                }
                                deferred.push(existing);
                            } else if first_dead.is_none() {
                                first_dead = Some(i);
                            }
                        }
                        if let Some(i) = first_dead {
                            slots[i] = Arc::downgrade(&arc);
                            break 'lookup None;
                        }
                    }
                }
            }
            Self::store_new_weak(&mut table, hash, Arc::downgrade(&arc));
            None
        };
        drop(deferred);
        existing.unwrap_or(arc)
    }

    /// Admits one new weak slot across new keys, `One -> Many` promotions, and `Many` pushes
    /// while enforcing [`MAX_LIVE_ENTRIES`] and amortized O(1) capacity growth.
    fn store_new_weak(table: &mut InternTable<T>, hash: u64, weak: Weak<T>) {
        let has_key = table
            .map
            .as_ref()
            .is_some_and(|map| map.contains_key(&hash));
        if !Self::can_admit_slot(table, !has_key) {
            return;
        }
        let map = table.map.get_or_insert_default();
        if let Some(bucket) = map.get_mut(&hash) {
            let promote = match bucket {
                Bucket::One(existing) => {
                    if existing.strong_count() == 0 {
                        *existing = weak;
                        return;
                    }
                    Some(mem::replace(existing, Weak::new()))
                }
                Bucket::Many(slots) => {
                    if let Some(dead) = slots.iter_mut().find(|w| w.strong_count() == 0) {
                        *dead = weak;
                        return;
                    }
                    slots.push(weak);
                    table.entries += 1;
                    return;
                }
            };
            if let Some(prev) = promote {
                *bucket = Bucket::Many(Box::new(vec![prev, weak]));
                table.entries += 1;
            }
        } else {
            map.insert(hash, Bucket::One(weak));
            table.entries += 1;
        }
    }

    fn prune_dead(table: &mut InternTable<T>) {
        let Some(map) = table.map.as_mut() else {
            table.entries = 0;
            table.saturated_misses = 0;
            return;
        };
        let mut live = 0usize;
        map.retain(|_, bucket| {
            let demote = match bucket {
                Bucket::One(weak) => {
                    if weak.strong_count() > 0 {
                        live += 1;
                        return true;
                    }
                    return false;
                }
                Bucket::Many(slots) => {
                    slots.retain(|w| w.strong_count() > 0);
                    match slots.len() {
                        0 => return false,
                        1 => slots.pop(),
                        n => {
                            live += n;
                            if slots.capacity() > n.saturating_mul(2) {
                                slots.shrink_to_fit();
                            }
                            return true;
                        }
                    }
                }
            };
            if let Some(only) = demote {
                *bucket = Bucket::One(only);
                live += 1;
                true
            } else {
                false
            }
        });
        table.entries = live;
        table.saturated_misses = 0;
    }

    /// Checks whether a new weak slot may be admitted, sweeping dead slots at capacity or every
    /// [`SATURATED_RESWEEP_STRIDE`] saturated misses at [`MAX_LIVE_ENTRIES`]. Reserves headroom on
    /// low-yield capacity sweeps (`< 25%` dead) so churn stays amortized O(1).
    fn can_admit_slot(table: &mut InternTable<T>, needs_map_slot: bool) -> bool {
        let mut swept = false;
        if table.entries >= MAX_LIVE_ENTRIES {
            if table.saturated_misses == 0 || table.saturated_misses >= SATURATED_RESWEEP_STRIDE {
                let before = table.entries;
                Self::prune_dead(table);
                swept = true;
                let freed = before.saturating_sub(table.entries);
                if table.entries >= MAX_LIVE_ENTRIES {
                    table.saturated_misses = 1;
                    return false;
                }
                if freed < usize::from(SATURATED_RESWEEP_STRIDE) {
                    table.saturated_misses = 1;
                }
            } else {
                table.saturated_misses = table.saturated_misses.saturating_add(1);
                return false;
            }
        }
        if needs_map_slot
            && let Some(map) = table.map.as_ref()
            && !map.is_empty()
            && map.len() >= map.capacity()
        {
            let before_keys = map.len();
            let dead = if swept {
                0
            } else {
                let before_entries = table.entries;
                Self::prune_dead(table);
                before_entries.saturating_sub(table.entries)
            };
            if let Some(map) = table.map.as_mut() {
                if !swept && dead.saturating_mul(4) >= before_keys {
                    if map.capacity() > map.len().saturating_mul(2).saturating_add(32) {
                        map.shrink_to(map.len().saturating_add(16));
                    }
                } else {
                    let headroom = before_keys
                        .saturating_div(4)
                        .max(1)
                        .min(MAX_LIVE_ENTRIES.saturating_sub(table.entries));
                    if headroom > 0 {
                        map.reserve(headroom);
                    }
                }
            }
        }
        table.entries < MAX_LIVE_ENTRIES
    }

    pub(super) fn prune(&self) {
        let dropped_empty = {
            let mut table = self.table.lock().unwrap_or_else(PoisonError::into_inner);
            if table.map.is_none() {
                return;
            }
            Self::prune_dead(&mut table);
            if table.map.as_ref().is_some_and(HashMap::is_empty) {
                table.entries = 0;
                table.map.take()
            } else {
                if let Some(map) = table.map.as_mut()
                    && map.capacity() > map.len().saturating_mul(2).saturating_add(16)
                {
                    map.shrink_to(map.len().saturating_add(16));
                }
                None
            }
        };
        drop(dropped_empty);
    }

    pub(super) fn table_bytes(&self) -> usize {
        let table = self.table.lock().unwrap_or_else(PoisonError::into_inner);
        let Some(map) = table.map.as_ref() else {
            return 0;
        };
        let base = map
            .capacity()
            .saturating_mul(size_of::<u64>() + size_of::<Bucket<T>>() + 1);
        map.values().fold(base, |acc, bucket| match bucket {
            Bucket::One(_) => acc,
            Bucket::Many(slots) => acc
                .saturating_add(size_of::<Vec<Weak<T>>>())
                .saturating_add(slots.capacity().saturating_mul(size_of::<Weak<T>>())),
        })
    }
}

#[cfg(target_pointer_width = "64")]
const _: () = assert!(size_of::<Bucket<Box<str>>>() == 16);
