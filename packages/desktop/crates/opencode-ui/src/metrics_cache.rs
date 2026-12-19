//! Bounded per-thread cache keyed by Rune's active [`rune::text::metrics_stamp`], released when
//! every live runtime on the thread rests.

use std::cell::{Cell, RefCell};
use std::collections::HashMap;
use std::hash::Hash;

type MetricsStamp = (u64, u64);

/// Bounded thread-local cache storing `Copy` values under `(MetricsStamp, K)`.
///
/// Lookups bypass caching when no stable stamp is available, release the internal [`RefCell`]
/// borrow before invoking the measurement callback (preventing re-entrant borrow panics), re-read
/// [`rune::text::metrics_stamp`] after measuring so mid-call font or metric shifts are never
/// stored, and register the caller's thread-rest hook once per thread on the first cached insert.
pub struct StampCache<K, V, const CAP: usize> {
    entries: RefCell<Option<HashMap<(MetricsStamp, K), V>>>,
    hook_registered: Cell<bool>,
}

impl<K, V, const CAP: usize> StampCache<K, V, CAP> {
    /// Creates an empty cache without allocating until the first cached insert.
    pub const fn new() -> Self {
        Self {
            entries: RefCell::new(None),
            hook_registered: Cell::new(false),
        }
    }

    /// Drops all cached entries and releases the backing map allocation.
    ///
    /// Uses [`RefCell::try_borrow_mut`] and drops the evicted map outside the borrow so calling
    /// from a thread-rest hook during an overlapping access never panics.
    pub fn clear(&self) {
        let evicted = self
            .entries
            .try_borrow_mut()
            .ok()
            .and_then(|mut entries| entries.take());
        drop(evicted);
    }
}

impl<K, V, const CAP: usize> Default for StampCache<K, V, CAP> {
    fn default() -> Self {
        Self::new()
    }
}

impl<K: Eq + Hash, V: Copy, const CAP: usize> StampCache<K, V, CAP> {
    /// Returns the cached value for `(stamp, key)` when present, otherwise runs `measure`.
    ///
    /// `measure` returns `Some((value, cacheable))`. When `cacheable` is `false`, or when
    /// [`rune::text::metrics_stamp`] is `None` or changes while `measure` runs, `Some(value)` is
    /// returned without inserting it or registering `clear_hook`.
    ///
    /// On insert at capacity (`CAP`) for a new key, entries from stale stamps are pruned first; if
    /// the map is still at capacity, it is cleared before inserting.
    pub fn get_or_measure(
        &self,
        key: K,
        clear_hook: fn(),
        measure: impl FnOnce() -> Option<(V, bool)>,
    ) -> Option<V> {
        let Some(stamp) = rune::text::metrics_stamp() else {
            return measure().map(|(value, _)| value);
        };
        let stamped_key = (stamp, key);
        if let Some(hit) = self
            .entries
            .try_borrow()
            .ok()
            .and_then(|entries| entries.as_ref()?.get(&stamped_key).copied())
        {
            return Some(hit);
        }
        let (value, cacheable) = measure()?;
        if !cacheable || CAP == 0 || rune::text::metrics_stamp() != Some(stamp) {
            return Some(value);
        }
        if !self.hook_registered.replace(true) {
            rune::register_thread_rest_hook(clear_hook);
        }
        if let Ok(mut entries) = self.entries.try_borrow_mut() {
            let map = entries.get_or_insert_default();
            if map.len() >= CAP && !map.contains_key(&stamped_key) {
                map.retain(|(entry_stamp, _), _| *entry_stamp == stamp);
                if map.len() >= CAP {
                    map.clear();
                }
            }
            map.insert(stamped_key, value);
        }
        Some(value)
    }
}
