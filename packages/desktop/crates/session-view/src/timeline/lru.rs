//! Bounded LRU map shared by timeline thread-locals (`projection`, `turn_cache`, `group_hash`).

use std::borrow::Borrow;
use std::collections::HashMap;
use std::collections::hash_map::Entry;
use std::hash::Hash;

struct Slot<V> {
    value: V,
    last_used: u64,
}

pub(crate) struct SessionLru<K, V, const N: usize> {
    map: HashMap<K, Slot<V>>,
    tick: u64,
}

impl<K, V, const N: usize> Default for SessionLru<K, V, N> {
    fn default() -> Self { Self::new() }
}

impl<K, V, const N: usize> SessionLru<K, V, N> {
    pub(crate) fn new() -> Self {
        const { assert!(N > 0) };
        Self { map: HashMap::new(), tick: 0 }
    }

    pub(crate) fn clear(&mut self) { self.map.clear(); }
}

impl<K: Eq + Hash, V, const N: usize> SessionLru<K, V, N> {
    pub(crate) fn get<Q: Hash + Eq + ?Sized>(&self, key: &Q) -> Option<&V> where K: Borrow<Q> {
        self.map.get(key).map(|s| &s.value)
    }

    pub(crate) fn get_mut<Q: Hash + Eq + ?Sized>(&mut self, key: &Q) -> Option<&mut V> where K: Borrow<Q> {
        let slot = self.map.get_mut(key)?;
        self.tick = self.tick.wrapping_add(1);
        slot.last_used = self.tick;
        Some(&mut slot.value)
    }

    pub(crate) fn remove<Q: Hash + Eq + ?Sized>(&mut self, key: &Q) -> Option<V> where K: Borrow<Q> {
        self.map.remove(key).map(|s| s.value)
    }

    pub(crate) fn keys(&self) -> impl Iterator<Item = &K> {
        self.map.keys()
    }

    pub(crate) fn retain(&mut self, mut keep: impl FnMut(&K, &mut V) -> bool) {
        self.map.retain(|k, s| keep(k, &mut s.value));
    }

    /// Retains at most the `keep` most recently used entries and trims excess map capacity.
    pub(crate) fn trim_to(&mut self, keep: usize) {
        if keep == 0 {
            self.map.clear();
            self.map.shrink_to_fit();
            return;
        }
        let evicted = self.map.len() > keep;
        if evicted {
            let mut ticks: Vec<u64> = self.map.values().map(|s| s.last_used).collect();
            let pivot = ticks.len() - keep;
            let (_, cutoff, _) = ticks.select_nth_unstable(pivot);
            let min_tick = *cutoff;
            self.map.retain(|_, s| s.last_used >= min_tick);
        }
        if self.map.is_empty() {
            self.map.shrink_to_fit();
        } else if evicted || self.map.capacity() > self.map.len().max(4).saturating_mul(2) {
            self.map.shrink_to(self.map.len());
        }
    }
}

pub(super) fn ensure_rest_hook() {
    thread_local! {
        static REGISTERED: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
    }
    REGISTERED.with(|done| {
        if !done.get() {
            done.set(true);
            rune::register_thread_rest_hook(rest_timeline_caches);
        }
    });
}

fn rest_timeline_caches() {
    let kept = super::projection::rest_trim();
    super::group_hash::rest_trim(&kept);
    super::turn_cache::rest_trim(&kept);
}

impl<K: Eq + Hash + Clone, V, const N: usize> SessionLru<K, V, N> {
    fn prepare(&mut self, key: &K) -> u64 {
        if self.map.len() >= N && !self.map.contains_key(key)
            && let Some(oldest) = self.map.iter().min_by_key(|(_, s)| s.last_used).map(|(k, _)| k.clone())
        {
            self.map.remove(&oldest);
        }
        self.tick = self.tick.wrapping_add(1);
        self.tick
    }

    pub(crate) fn insert_or_evict(&mut self, key: K, value: V) -> &mut V {
        let tick = self.prepare(&key);
        match self.map.entry(key) {
            Entry::Occupied(occ) => { let s = occ.into_mut(); *s = Slot { value, last_used: tick }; &mut s.value }
            Entry::Vacant(vac) => &mut vac.insert(Slot { value, last_used: tick }).value,
        }
    }

    pub(crate) fn get_or_insert_with(&mut self, key: K, init: impl FnOnce() -> V) -> (&mut V, bool) {
        let tick = self.prepare(&key);
        match self.map.entry(key) {
            Entry::Occupied(occ) => { let s = occ.into_mut(); s.last_used = tick; (&mut s.value, true) }
            Entry::Vacant(vac) => (&mut vac.insert(Slot { value: init(), last_used: tick }).value, false),
        }
    }
}
