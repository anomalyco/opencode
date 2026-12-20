//! O(1) hash-indexed weak-reference intern table.
//!
//! Retains live (`strong_count() > 0`) interned values up to [`MAX_LIVE_ENTRIES`] weak slots
//! without fixed-slot round-robin eviction thrash. Sweeps dead weak slots when `len == capacity`
//! (shrinking with hysteresis when `>= 25%` are dead, or reserving headroom to keep churn
//! amortized O(1)), throttles re-sweeps when saturated at [`MAX_LIVE_ENTRIES`] so rejected
//! misses stay O(1), and trims on explicit [`WeakInterner::prune`] sweeps (called by memory
//! reclaim).

use std::collections::HashMap;
use std::collections::hash_map::Entry;
use std::hash::{BuildHasherDefault, Hasher};
use std::mem;
use std::sync::{Arc, Mutex, PoisonError, Weak};

/// Pass-through `u64` hasher for keys already pre-hashed with seeded SipHash-1-3 (`RandomState`),
/// avoiding a redundant second SipHash pass inside [`InternTable`].
#[derive(Default)]
struct IdentityU64Hasher(u64);

impl Hasher for IdentityU64Hasher {
    #[inline]
    fn finish(&self) -> u64 {
        self.0
    }

    #[inline]
    fn write(&mut self, bytes: &[u8]) {
        for chunk in bytes.chunks(8) {
            let mut buf = [0u8; 8];
            buf[..chunk.len()].copy_from_slice(chunk);
            self.0 ^= u64::from_ne_bytes(buf);
        }
    }

    #[inline]
    fn write_u64(&mut self, i: u64) {
        self.0 = i;
    }
}

type BucketMap<T> = HashMap<u64, Bucket<T>, BuildHasherDefault<IdentityU64Hasher>>;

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

enum BucketHit<T> {
    Match(Arc<T>),
    Dead(usize),
    Collision,
}

struct InternTable<T> {
    /// Lazily initialized so `WeakInterner::new()` is `const fn` and empty interners hold `0 B`.
    map: Option<BucketMap<T>>,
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
            let mut guard = self.table.lock().unwrap_or_else(PoisonError::into_inner);
            let table = &mut *guard;
            let at_limit = table.entries >= MAX_LIVE_ENTRIES;
            let needs_map_slot = if let Some(map) = table.map.as_mut() {
                if map.len() < map.capacity() {
                    // Spare headroom (`growth_left > 0`): `entry()` will not call `reserve(1)`
                    // before returning `Vacant`.
                    match map.entry(hash) {
                        Entry::Occupied(mut occupied) => {
                            let bucket = occupied.get_mut();
                            match Self::probe_bucket(bucket, &value, &matches, &mut deferred) {
                                BucketHit::Match(arc) => break 'lookup arc,
                                BucketHit::Dead(idx) => {
                                    let new_arc = Arc::new(make(value));
                                    Self::replace_dead(bucket, idx, Arc::downgrade(&new_arc));
                                    break 'lookup new_arc;
                                }
                                BucketHit::Collision => {
                                    if !at_limit {
                                        let new_arc = Arc::new(make(value));
                                        if Self::insert_into_bucket(bucket, Arc::downgrade(&new_arc)) {
                                            table.entries += 1;
                                        }
                                        break 'lookup new_arc;
                                    }
                                    false
                                }
                            }
                        }
                        Entry::Vacant(vacant) => {
                            if !at_limit {
                                let new_arc = Arc::new(make(value));
                                vacant.insert(Bucket::One(Arc::downgrade(&new_arc)));
                                table.entries += 1;
                                break 'lookup new_arc;
                            }
                            true
                        }
                    }
                } else if let Some(bucket) = map.get_mut(&hash) {
                    // At capacity (`len >= capacity`): probe via `get_mut` first so hits, dead
                    // slots, collisions, and misses never trigger `entry()`'s `reserve(1)` before
                    // `can_admit_slot` sweeps dead entries.
                    match Self::probe_bucket(bucket, &value, &matches, &mut deferred) {
                        BucketHit::Match(arc) => break 'lookup arc,
                        BucketHit::Dead(idx) => {
                            let new_arc = Arc::new(make(value));
                            Self::replace_dead(bucket, idx, Arc::downgrade(&new_arc));
                            break 'lookup new_arc;
                        }
                        BucketHit::Collision => {
                            if !at_limit {
                                let new_arc = Arc::new(make(value));
                                if Self::insert_into_bucket(bucket, Arc::downgrade(&new_arc)) {
                                    table.entries += 1;
                                }
                                break 'lookup new_arc;
                            }
                            false
                        }
                    }
                } else {
                    true
                }
            } else {
                true
            };
            let new_arc = Arc::new(make(value));
            Self::store_new_weak(table, hash, Arc::downgrade(&new_arc), needs_map_slot);
            new_arc
        };
        drop(deferred);
        out
    }

    fn probe_bucket<V>(
        bucket: &Bucket<T>,
        value: &V,
        matches: &impl Fn(&T, &V) -> bool,
        deferred: &mut Vec<Arc<T>>,
    ) -> BucketHit<T> {
        match bucket {
            Bucket::One(weak) => match weak.upgrade() {
                Some(arc) if matches(&arc, value) => BucketHit::Match(arc),
                Some(arc) => {
                    deferred.push(arc);
                    BucketHit::Collision
                }
                None => BucketHit::Dead(0),
            },
            Bucket::Many(slots) => {
                let mut first_dead: Option<usize> = None;
                for (i, weak) in slots.iter().enumerate() {
                    if let Some(arc) = weak.upgrade() {
                        if matches(&arc, value) {
                            return BucketHit::Match(arc);
                        }
                        deferred.push(arc);
                    } else if first_dead.is_none() {
                        first_dead = Some(i);
                    }
                }
                first_dead.map_or(BucketHit::Collision, BucketHit::Dead)
            }
        }
    }

    fn replace_dead(bucket: &mut Bucket<T>, idx: usize, weak: Weak<T>) {
        match bucket {
            Bucket::One(slot) => *slot = weak,
            Bucket::Many(slots) => {
                if let Some(slot) = slots.get_mut(idx) {
                    *slot = weak;
                }
            }
        }
    }

    /// Inserts `weak` into an existing `bucket`, reusing any dead slot in place and returning
    /// `true` when the total slot count grew by one.
    fn insert_into_bucket(bucket: &mut Bucket<T>, weak: Weak<T>) -> bool {
        let prev = match bucket {
            Bucket::One(existing) => {
                if existing.strong_count() == 0 {
                    *existing = weak;
                    return false;
                }
                mem::replace(existing, Weak::new())
            }
            Bucket::Many(slots) => {
                if let Some(dead) = slots.iter_mut().find(|w| w.strong_count() == 0) {
                    *dead = weak;
                    return false;
                }
                slots.push(weak);
                return true;
            }
        };
        *bucket = Bucket::Many(Box::new(vec![prev, weak]));
        true
    }

    /// Slow-path admission when uninitialized, saturated at [`MAX_LIVE_ENTRIES`], or at
    /// backing-map capacity, enforcing sweep/shrink/reserve hysteresis before inserting.
    fn store_new_weak(table: &mut InternTable<T>, hash: u64, weak: Weak<T>, needs_map_slot: bool) {
        if !Self::can_admit_slot(table, needs_map_slot) {
            return;
        }
        let map = table.map.get_or_insert_default();
        if !needs_map_slot
            && let Some(bucket) = map.get_mut(&hash)
        {
            if Self::insert_into_bucket(bucket, weak) {
                table.entries += 1;
            }
            return;
        }
        map.insert(hash, Bucket::One(weak));
        table.entries += 1;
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
