//! Indexed byte-budgeted LRU storage for attached and deferred [`DiffSyntaxData`](super::DiffSyntaxData)
//! full-file sources (`O(1)` lookup, touch, insertion, removal, and oldest-entry eviction with zero
//! `unsafe` code and zero heap allocation when empty).

use std::collections::{HashMap, hash_map::Entry};
use std::sync::Arc;

const NONE: u32 = u32::MAX;

/// Line-indexed view over the exact `Arc<str>` shared with `rune_kit::diff::DiffState` (1x text RAM).
pub(crate) struct SharedLines {
    pub(crate) text: Arc<str>,
    starts: Box<[u32]>,
}

impl SharedLines {
    pub(crate) fn new(text: Arc<str>) -> Self {
        let mut starts = if text.is_empty() { Vec::new() } else { vec![0u32] };
        starts.extend(
            text.match_indices('\n')
                .filter_map(|(i, _)| (i + 1 < text.len()).then_some((i + 1) as u32)),
        );
        Self { text, starts: starts.into_boxed_slice() }
    }

    pub(crate) fn len(&self) -> u32 { self.starts.len() as u32 }

    pub(crate) fn line(&self, n: u32) -> Option<&str> {
        let idx = (n as usize).checked_sub(1)?;
        let start = *self.starts.get(idx)? as usize;
        let end = self.starts.get(idx + 1).map_or(self.text.len(), |&v| v as usize);
        Some(self.text[start..end].trim_end_matches(['\r', '\n']))
    }

    /// 1x shared `Arc<str>` bytes + 2x `u32` line-start tables (DiffState + DiffSyntax).
    pub(crate) fn bytes(&self) -> usize {
        self.text.len().saturating_add(self.starts.len() * size_of::<u32>() * 2)
    }
}

struct Slot<V> {
    key: usize,
    value: V,
    bytes: usize,
    prev: u32,
    next: u32,
}

/// Insertion/LRU-ordered map keyed by file index, backed by an indexed doubly-linked arena and a
/// running saturating byte total (`head` = oldest, `tail` = most recently inserted or touched).
pub(crate) struct SourceLru<V> {
    slots: Vec<Option<Slot<V>>>,
    free: Vec<u32>,
    index: HashMap<usize, u32>,
    head: u32,
    tail: u32,
    bytes: usize,
}

impl<V> Default for SourceLru<V> {
    fn default() -> Self { Self::new() }
}

impl<V> SourceLru<V> {
    pub(crate) fn new() -> Self {
        Self { slots: Vec::new(), free: Vec::new(), index: HashMap::new(), head: NONE, tail: NONE, bytes: 0 }
    }

    fn with_capacity(cap: usize) -> Self {
        Self {
            slots: Vec::with_capacity(cap),
            free: Vec::new(),
            index: HashMap::with_capacity(cap),
            head: NONE,
            tail: NONE,
            bytes: 0,
        }
    }

    pub(crate) fn len(&self) -> usize { self.index.len() }
    pub(crate) fn is_empty(&self) -> bool { self.index.is_empty() }
    pub(crate) fn bytes(&self) -> usize { self.bytes }
    pub(crate) fn contains(&self, key: usize) -> bool { self.index.contains_key(&key) }

    pub(crate) fn get(&self, key: usize) -> Option<&V> {
        let &idx = self.index.get(&key)?;
        self.slot_ref(idx).map(|slot| &slot.value)
    }

    /// Inserts or replaces `key`, moves it to the most-recent tail, updates the running byte total,
    /// and returns any previously stored value for `key`.
    pub(crate) fn insert(&mut self, key: usize, value: V, bytes: usize) -> Option<V> {
        match self.index.entry(key) {
            Entry::Occupied(entry) => {
                let idx = *entry.get();
                let slot = self.slot_mut(idx)?;
                let old_value = std::mem::replace(&mut slot.value, value);
                let old_bytes = std::mem::replace(&mut slot.bytes, bytes);
                self.replace_bytes(old_bytes, bytes);
                if idx != self.tail {
                    self.detach(idx);
                    self.push_back(idx);
                }
                Some(old_value)
            }
            Entry::Vacant(entry) => {
                let idx = self.free.pop().unwrap_or_else(|| {
                    assert!(self.slots.len() < NONE as usize, "SourceLru slot capacity exceeded");
                    let next_idx = self.slots.len() as u32;
                    self.slots.push(None);
                    next_idx
                });
                if let Some(cell) = self.slots.get_mut(idx as usize) {
                    *cell = Some(Slot { key, value, bytes, prev: NONE, next: NONE });
                }
                entry.insert(idx);
                self.push_back(idx);
                self.bytes = self.bytes.saturating_add(bytes);
                None
            }
        }
    }

    /// Moves an existing `key` to the most-recent tail and returns `true`, or `false` if absent.
    pub(crate) fn touch(&mut self, key: usize) -> bool {
        let Some(&idx) = self.index.get(&key) else { return false };
        if idx != self.tail {
            self.detach(idx);
            self.push_back(idx);
        }
        true
    }

    pub(crate) fn remove(&mut self, key: usize) -> Option<V> {
        let idx = self.index.remove(&key)?;
        self.remove_slot(idx).map(|slot| slot.value)
    }

    /// Removes and returns the oldest entry whose key satisfies `pred`.
    pub(crate) fn pop_oldest_where(&mut self, pred: impl FnMut(usize) -> bool) -> Option<(usize, V)> {
        let idx = self.find_oldest_idx(pred)?;
        let slot = self.remove_slot(idx)?;
        self.index.remove(&slot.key);
        Some((slot.key, slot.value))
    }

    pub(crate) fn shrink_if_empty(&mut self) {
        if !self.index.is_empty() { return; }
        self.slots.clear();
        self.slots.shrink_to_fit();
        self.free.clear();
        self.free.shrink_to_fit();
        self.index.shrink_to_fit();
        self.head = NONE;
        self.tail = NONE;
        self.bytes = 0;
    }

    fn shrink_slack(&mut self) {
        let len = self.index.len();
        if len == 0 {
            self.shrink_if_empty();
            return;
        }
        let limit = len.max(2).saturating_mul(2);
        if self.slots.capacity() > limit || self.free.capacity() > limit {
            let mut compact = Self::with_capacity(len);
            let mut cur = self.head;
            while let Some(slot) = self.take_slot(cur) {
                cur = slot.next;
                compact.insert(slot.key, slot.value, slot.bytes);
            }
            *self = compact;
            return;
        }
        if self.index.capacity() > limit { self.index.shrink_to(len); }
    }

    /// Iterates entries from oldest to newest.
    pub(crate) fn iter(&self) -> SourceLruIter<'_, V> {
        SourceLruIter { slots: &self.slots, cur: self.head }
    }

    /// Consumes the map into a `Vec` ordered from oldest to newest.
    pub(crate) fn into_vec(mut self) -> Vec<(usize, V)> {
        let mut out = Vec::with_capacity(self.index.len());
        let mut cur = self.head;
        while let Some(slot) = self.take_slot(cur) {
            cur = slot.next;
            out.push((slot.key, slot.value));
        }
        out
    }

    /// Consumes the map into values ordered from oldest to newest.
    pub(crate) fn into_values(mut self) -> Vec<V> {
        let mut out = Vec::with_capacity(self.index.len());
        let mut cur = self.head;
        while let Some(slot) = self.take_slot(cur) {
            cur = slot.next;
            out.push(slot.value);
        }
        out
    }

    fn slot_ref(&self, idx: u32) -> Option<&Slot<V>> {
        if idx == NONE { return None; }
        self.slots.get(idx as usize)?.as_ref()
    }

    fn slot_mut(&mut self, idx: u32) -> Option<&mut Slot<V>> {
        if idx == NONE { return None; }
        self.slots.get_mut(idx as usize)?.as_mut()
    }

    fn take_slot(&mut self, idx: u32) -> Option<Slot<V>> {
        if idx == NONE { return None; }
        self.slots.get_mut(idx as usize)?.take()
    }

    fn find_oldest_idx(&self, mut pred: impl FnMut(usize) -> bool) -> Option<u32> {
        let mut cur = self.head;
        while let Some(slot) = self.slot_ref(cur) {
            if pred(slot.key) { return Some(cur); }
            cur = slot.next;
        }
        None
    }

    fn detach(&mut self, idx: u32) {
        let Some((prev, next)) = self.slot_mut(idx).map(|slot| {
            let neighbors = (slot.prev, slot.next);
            slot.prev = NONE;
            slot.next = NONE;
            neighbors
        }) else { return };
        if let Some(prev_slot) = self.slot_mut(prev) { prev_slot.next = next; } else { self.head = next; }
        if let Some(next_slot) = self.slot_mut(next) { next_slot.prev = prev; } else { self.tail = prev; }
    }

    fn push_back(&mut self, idx: u32) {
        let prev = self.tail;
        if let Some(slot) = self.slot_mut(idx) {
            slot.prev = prev;
            slot.next = NONE;
        }
        if let Some(tail_slot) = self.slot_mut(prev) { tail_slot.next = idx; } else { self.head = idx; }
        self.tail = idx;
    }

    fn remove_slot(&mut self, idx: u32) -> Option<Slot<V>> {
        self.detach(idx);
        let slot = self.take_slot(idx)?;
        self.free.push(idx);
        if self.bytes == usize::MAX {
            self.recompute_bytes();
        } else {
            self.bytes = self.bytes.saturating_sub(slot.bytes);
        }
        Some(slot)
    }

    fn replace_bytes(&mut self, old_bytes: usize, new_bytes: usize) {
        if self.bytes == usize::MAX {
            self.recompute_bytes();
            return;
        }
        self.bytes = self.bytes.saturating_sub(old_bytes).saturating_add(new_bytes);
    }

    #[cold]
    #[inline(never)]
    fn recompute_bytes(&mut self) {
        self.bytes = self.slots.iter().flatten().fold(0usize, |acc, slot| acc.saturating_add(slot.bytes));
    }
}

pub(crate) struct SourceLruIter<'a, V> {
    slots: &'a [Option<Slot<V>>],
    cur: u32,
}

impl<'a, V> Iterator for SourceLruIter<'a, V> {
    type Item = (&'a usize, &'a V);

    fn next(&mut self) -> Option<Self::Item> {
        if self.cur == NONE { return None; }
        let slot = self.slots.get(self.cur as usize)?.as_ref()?;
        self.cur = slot.next;
        Some((&slot.key, &slot.value))
    }
}

fn evict_over_budget(
    attached: &mut SourceLru<SharedLines>,
    deferred: &mut SourceLru<Arc<str>>,
    max_bytes: usize,
    skip: (usize, Option<usize>),
    evicted: &mut Vec<(usize, SharedLines)>,
    evicted_deferred: &mut Vec<Arc<str>>,
) {
    let can_evict = |f: usize| f != skip.0 && skip.1 != Some(f);
    while attached.bytes().saturating_add(deferred.bytes()) > max_bytes {
        if let Some((_, text)) = deferred.pop_oldest_where(can_evict) {
            evicted_deferred.push(text);
            continue;
        }
        let Some(entry) = attached.pop_oldest_where(can_evict) else { break };
        evicted.push(entry);
    }
}

pub(super) fn attach_source(
    attached: &mut SourceLru<SharedLines>,
    deferred: &mut SourceLru<Arc<str>>,
    file: usize,
    src: SharedLines,
    active: Option<usize>,
    max_bytes: usize,
) -> (Vec<(usize, SharedLines)>, Vec<Arc<str>>) {
    let mut evicted = Vec::new();
    let mut evicted_deferred = Vec::new();
    if let Some(old_def) = deferred.remove(file) { evicted_deferred.push(old_def); }
    let bytes = src.bytes();
    if let Some(old_src) = attached.insert(file, src, bytes) { evicted.push((file, old_src)); }
    evict_over_budget(attached, deferred, max_bytes, (file, active), &mut evicted, &mut evicted_deferred);
    deferred.shrink_if_empty();
    (evicted, evicted_deferred)
}

pub(super) fn trim_inactive_sources(
    attached: &mut SourceLru<SharedLines>,
    deferred: &mut SourceLru<Arc<str>>,
    active: usize,
    max_bytes: usize,
    strip_sources: bool,
) -> (Vec<(usize, SharedLines)>, Vec<Arc<str>>) {
    let mut detached = Vec::new();
    let mut evicted_deferred = Vec::new();
    if strip_sources {
        evict_over_budget(attached, deferred, max_bytes, (active, None), &mut detached, &mut evicted_deferred);
    } else if attached.len() > 1 || (attached.len() == 1 && !attached.contains(active)) {
        let mut keep = SourceLru::new();
        for (f, src) in std::mem::take(attached).into_vec() {
            if f == active {
                let bytes = src.bytes();
                keep.insert(f, src, bytes);
                continue;
            }
            if !deferred.contains(f) {
                let len = src.text.len();
                deferred.insert(f, Arc::clone(&src.text), len);
            }
            detached.push((f, src));
        }
        *attached = keep;
    }
    deferred.shrink_if_empty();
    attached.shrink_slack();
    (detached, evicted_deferred)
}
