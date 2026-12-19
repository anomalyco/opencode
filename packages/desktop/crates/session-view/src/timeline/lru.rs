//! Bounded LRU map shared by timeline thread-locals (`projection`, `turn_cache`, `group_hash`).

use std::borrow::Borrow;
use std::collections::hash_map::Entry;
use std::hash::Hash;

use rustc_hash::FxHashMap;

struct Slot<V> {
    value: V,
    last_used: u64,
}

pub(crate) struct SessionLru<K, V, const N: usize> {
    map: FxHashMap<K, Slot<V>>,
    tick: u64,
}

impl<K, V, const N: usize> Default for SessionLru<K, V, N> {
    fn default() -> Self { Self::new() }
}

impl<K, V, const N: usize> SessionLru<K, V, N> {
    pub(crate) fn new() -> Self {
        const { assert!(N > 0) };
        Self { map: FxHashMap::default(), tick: 0 }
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

    pub(crate) fn iter(&self) -> impl Iterator<Item = (&K, &V)> {
        self.map.iter().map(|(k, s)| (k, &s.value))
    }

    pub(crate) fn values_mut(&mut self) -> impl Iterator<Item = &mut V> {
        self.map.values_mut().map(|s| &mut s.value)
    }

    /// Approximate backing table bytes for the underlying `HashMap` (excluding heap data inside `K`/`V`).
    pub(crate) fn table_bytes(&self) -> usize {
        self.map.capacity().saturating_mul(std::mem::size_of::<K>() + std::mem::size_of::<Slot<V>>() + 1)
    }

    /// Retains entries matching `keep` and shrinks excess map capacity.
    pub(crate) fn retain_and_shrink(&mut self, mut keep: impl FnMut(&K, &mut V) -> bool) {
        let before = self.map.len();
        self.map.retain(|k, s| keep(k, &mut s.value));
        if self.map.is_empty() {
            self.map.shrink_to_fit();
        } else if self.map.len() < before || self.map.capacity() > self.map.len().max(4).saturating_mul(2) {
            self.map.shrink_to(self.map.len());
        }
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

/// True when `(by, dirty)` is a verified prepend whose prior leading/trailing anchors match `t`.
pub(super) fn prepend_matches(
    t: &opencode_kit::model::Transcript,
    old_len: usize,
    first_id: Option<&str>,
    last_id: Option<&str>,
    by: usize,
    dirty: usize,
) -> bool {
    use opencode_kit::model::Message;
    by > 0
        && dirty > by
        && first_id.is_some_and(|id| !id.is_empty())
        && t.messages.get(by).map(Message::id) == first_id
        && (dirty != usize::MAX
            || (old_len.checked_add(by) == Some(t.messages.len())
                && t.messages.last().map(Message::id) == last_id))
}

/// Updates `slot` to match `next` without reallocating when already equal or reusing capacity.
pub(super) fn sync_opt_str(slot: &mut Option<String>, next: Option<&str>) {
    match (slot, next) {
        (Some(cur), Some(val)) if cur == val => {}
        (Some(cur), Some(val)) => { cur.clear(); cur.push_str(val); }
        (slot, Some(val)) => *slot = Some(val.to_owned()),
        (slot, None) => *slot = None,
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

macro_rules! borrowed_tuple_key {
    (
        $vis:vis struct $owned:ident($($fvis:vis $fty:ty),+ $(,)?);
        trait $trait_name:ident -> ($($bty:ty),+ $(,)?) { |$k:ident| $to_parts:expr }
    ) => {
        #[derive(Clone)]
        $vis struct $owned($($fvis $fty),+);

        $vis trait $trait_name {
            fn parts(&self) -> ($($bty),+);
        }

        impl $trait_name for $owned {
            fn parts(&self) -> ($($bty),+) {
                let $k = self;
                $to_parts
            }
        }
        impl $trait_name for ($($bty),+) {
            fn parts(&self) -> ($($bty),+) { *self }
        }
        impl PartialEq for $owned {
            fn eq(&self, other: &Self) -> bool { self.parts() == other.parts() }
        }
        impl Eq for $owned {}
        impl std::hash::Hash for $owned {
            fn hash<H: std::hash::Hasher>(&self, state: &mut H) { self.parts().hash(state); }
        }
        impl<'a> std::borrow::Borrow<dyn $trait_name + 'a> for $owned {
            fn borrow(&self) -> &(dyn $trait_name + 'a) { self }
        }
        impl PartialEq for dyn $trait_name + '_ {
            fn eq(&self, other: &Self) -> bool { self.parts() == other.parts() }
        }
        impl Eq for dyn $trait_name + '_ {}
        impl std::hash::Hash for dyn $trait_name + '_ {
            fn hash<H: std::hash::Hasher>(&self, state: &mut H) { self.parts().hash(state); }
        }
    };
}
pub(crate) use borrowed_tuple_key;

borrowed_tuple_key! {
    pub(super) struct OwnedSessionKey(pub(super) u64, pub(super) String);
    trait SessionKey -> (u64, &str) { |k| (k.0, &k.1) }
}

pub(super) fn trim_kept_sessions<V, const N: usize>(
    cell: &std::cell::RefCell<SessionLru<OwnedSessionKey, V, N>>,
    kept: &[(u64, String)],
    mut on_kept: impl FnMut(&mut V),
) {
    let Ok(mut m) = cell.try_borrow_mut() else { return };
    if kept.is_empty() {
        m.trim_to(0);
        return;
    }
    m.retain_and_shrink(|k, sc| {
        let keep = kept.iter().any(|(src, id)| *src == k.0 && id == &k.1);
        if keep {
            on_kept(sc);
        }
        keep
    });
}

fn rest_timeline_caches() {
    super::tls::rest_trim(None, true);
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
