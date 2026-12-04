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

    #[allow(dead_code)]
    pub(crate) fn retain(&mut self, mut keep: impl FnMut(&K, &mut V) -> bool) {
        self.map.retain(|k, s| keep(k, &mut s.value));
    }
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
