//! Insertion-ordered map backed by a dense `Vec` and a hash index, without `indexmap`.

#![forbid(unsafe_code)]

use std::borrow::Borrow;
use std::collections::HashMap;
use std::hash::Hash;

/// Insertion-ordered map with `O(1)` expected lookup and insert.
///
/// Overwriting an existing key replaces its value in place without changing its position.
#[derive(Clone, Debug)]
pub struct OrderMap<K, V> {
    entries: Vec<(K, V)>,
    index: HashMap<K, usize>,
}

/// Borrowing iterator over `(key, value)` pairs in insertion order.
pub struct Iter<'a, K, V>(std::slice::Iter<'a, (K, V)>);

impl<'a, K, V> Iterator for Iter<'a, K, V> {
    type Item = (&'a K, &'a V);

    fn next(&mut self) -> Option<Self::Item> {
        self.0.next().map(|(k, v)| (k, v))
    }

    fn size_hint(&self) -> (usize, Option<usize>) {
        self.0.size_hint()
    }
}

impl<K, V> ExactSizeIterator for Iter<'_, K, V> {
    fn len(&self) -> usize {
        self.0.len()
    }
}

impl<K, V> Default for OrderMap<K, V> {
    fn default() -> Self {
        Self::new()
    }
}

impl<K, V> OrderMap<K, V> {
    /// Creates an empty map without allocating.
    pub fn new() -> Self {
        Self {
            entries: Vec::new(),
            index: HashMap::new(),
        }
    }

    /// Returns the number of entries in the map.
    pub fn len(&self) -> usize {
        self.entries.len()
    }

    /// Returns `true` when the map contains no entries.
    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    /// Returns a reference to the value stored for `key`, if present.
    pub fn get<Q>(&self, key: &Q) -> Option<&V>
    where
        K: Borrow<Q> + Eq + Hash,
        Q: Eq + Hash + ?Sized,
    {
        let &idx = self.index.get(key)?;
        self.entries.get(idx).map(|(_, v)| v)
    }

    /// Inserts `key` with `value`, replacing the existing value in place if present.
    pub fn insert(&mut self, key: K, value: V) -> Option<V>
    where
        K: Eq + Hash + Clone,
    {
        if let Some(slot) = self
            .index
            .get(&key)
            .and_then(|&idx| self.entries.get_mut(idx))
        {
            return Some(std::mem::replace(&mut slot.1, value));
        }
        let idx = self.entries.len();
        self.index.insert(key.clone(), idx);
        self.entries.push((key, value));
        None
    }

    /// Retains only the entries matching `keep`, preserving their relative insertion order.
    pub fn retain(&mut self, mut keep: impl FnMut(&K, &mut V) -> bool)
    where
        K: Eq + Hash + Clone,
    {
        let before = self.entries.len();
        self.entries.retain_mut(|(k, v)| keep(k, v));
        if self.entries.len() == before {
            return;
        }
        self.index.clear();
        for (idx, (k, _)) in self.entries.iter().enumerate() {
            self.index.insert(k.clone(), idx);
        }
    }

    /// Iterates over `(&K, &V)` pairs in insertion order.
    pub fn iter(&self) -> Iter<'_, K, V> {
        Iter(self.entries.iter())
    }

    /// Iterates over keys in insertion order.
    pub fn keys(&self) -> impl Iterator<Item = &K> {
        self.entries.iter().map(|(k, _)| k)
    }

    /// Iterates over values in insertion order.
    pub fn values(&self) -> impl Iterator<Item = &V> {
        self.entries.iter().map(|(_, v)| v)
    }
}

impl<K: Eq + Hash + Clone, V> Extend<(K, V)> for OrderMap<K, V> {
    fn extend<T: IntoIterator<Item = (K, V)>>(&mut self, iter: T) {
        let iter = iter.into_iter();
        let (lower, _) = iter.size_hint();
        self.entries.reserve(lower);
        self.index.reserve(lower);
        for (k, v) in iter {
            self.insert(k, v);
        }
    }
}

impl<K: Eq + Hash + Clone, V, const N: usize> From<[(K, V); N]> for OrderMap<K, V> {
    fn from(items: [(K, V); N]) -> Self {
        let mut map = Self::new();
        map.extend(items);
        map
    }
}

impl<K, V> IntoIterator for OrderMap<K, V> {
    type Item = (K, V);
    type IntoIter = std::vec::IntoIter<(K, V)>;

    fn into_iter(self) -> Self::IntoIter {
        self.entries.into_iter()
    }
}

impl<'a, K, V> IntoIterator for &'a OrderMap<K, V> {
    type Item = (&'a K, &'a V);
    type IntoIter = Iter<'a, K, V>;

    fn into_iter(self) -> Self::IntoIter {
        self.iter()
    }
}
