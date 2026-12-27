//! Compact row-ID lookup and lazy parent-to-children adjacency indices for [`super::Catalog`].

use std::collections::HashMap;
use std::hash::Hasher;

use opencode_kit::model::SessionInfo;
use rustc_hash::FxHasher;

/// Sentinel session index marking an unoccupied slot in [`RowIndex`] or end-of-list in
/// [`ChildrenIndex`].
pub(super) const EMPTY_SLOT: u32 = u32::MAX;

/// Maximum parent-hop distance counted as a descendant (`ancestors(id).take(32)` visits `id` at
/// hop `0` plus up to `31` parent links `1..=31`).
const MAX_DESCENDANT_DEPTH: usize = 31;

#[inline]
fn hash_id(id: &str) -> u32 {
    let mut h = FxHasher::default();
    h.write(id.as_bytes());
    let v = h.finish();
    (v as u32) ^ ((v >> 32) as u32)
}

#[inline]
fn resize_empty(vec: &mut Vec<u32>, target: usize) {
    if vec.capacity() < target {
        let headroom = (target / 8).clamp(16, 512);
        let add = target.saturating_sub(vec.len()).saturating_add(headroom);
        vec.reserve_exact(add);
    }
    vec.resize(target, EMPTY_SLOT);
}

/// Compact open-addressed `(hash32, session_idx)` table (`8 B/slot`, zero `Arc` clones).
/// Collisions are resolved by verifying `sessions[session_idx as usize].id.as_str() == id`.
#[derive(Default)]
pub(super) struct RowIndex {
    slots: Vec<(u32, u32)>,
    len: usize,
}

impl RowIndex {
    #[inline]
    pub(super) fn len(&self) -> usize {
        self.len
    }

    #[inline]
    fn table_cap(count: usize) -> usize {
        count
            .saturating_add(count / 2)
            .saturating_add(1)
            .max(16)
            .next_power_of_two()
    }

    pub(super) fn rebuild(&mut self, sessions: &[SessionInfo]) {
        let cap = Self::table_cap(sessions.len());
        self.slots.clear();
        if self.slots.capacity() > cap.saturating_mul(2).saturating_add(64) {
            self.slots.shrink_to(cap);
        }
        self.slots.resize(cap, (0, EMPTY_SLOT));
        self.len = 0;
        self.insert_range(sessions, 0);
    }

    pub(super) fn push_range(&mut self, sessions: &[SessionInfo], start_idx: usize) {
        let added = sessions.len().saturating_sub(start_idx);
        if self.slots.len() < Self::table_cap(self.len.saturating_add(added)) {
            self.rebuild(sessions);
            return;
        }
        self.insert_range(sessions, start_idx);
    }

    fn insert_range(&mut self, sessions: &[SessionInfo], start_idx: usize) {
        let cap = self.slots.len();
        let mask = cap - 1;
        for (i, s) in sessions.iter().enumerate().skip(start_idx) {
            let Ok(idx) = u32::try_from(i) else { break };
            if idx == EMPTY_SLOT {
                break;
            }
            let id = s.id.as_str();
            let h = hash_id(id);
            let mut pos = (h as usize) & mask;
            for _ in 0..cap {
                let (sh, si) = self.slots[pos];
                if si == EMPTY_SLOT {
                    self.slots[pos] = (h, idx);
                    self.len += 1;
                    break;
                }
                if sh == h && sessions[si as usize].id.as_str() == id {
                    break;
                }
                pos = (pos + 1) & mask;
            }
        }
    }

    #[inline]
    pub(super) fn get(&self, sessions: &[SessionInfo], id: &str) -> Option<u32> {
        let cap = self.slots.len();
        if cap == 0 {
            return None;
        }
        let mask = cap - 1;
        let h = hash_id(id);
        let mut pos = (h as usize) & mask;
        for _ in 0..cap {
            let (sh, si) = self.slots[pos];
            if si == EMPTY_SLOT {
                return None;
            }
            if sh == h
                && let Some(row) = sessions.get(si as usize)
                && row.id.as_str() == id
            {
                return Some(si);
            }
            pos = (pos + 1) & mask;
        }
        None
    }

    #[inline]
    pub(super) fn heap_bytes(&self) -> usize {
        self.slots.capacity().saturating_mul(size_of::<(u32, u32)>())
    }
}

/// Intrusive parent-to-children adjacency index (`8 B/row` plus a map of unloaded parent IDs,
/// empty when every child's parent is present). Built lazily only when `sessions` has unique IDs
/// (`row.len() == sessions.len()`), and extended in `O(added)` on tail appends.
pub(super) struct ChildrenIndex {
    first_child: Vec<u32>,
    next_sibling: Vec<u32>,
    /// Head row index (threaded through `next_sibling`) for children whose `parent` is not yet in
    /// `sessions`, so descendant walks for unloaded parents and late parent arrivals stay `O(1)`.
    orphans: HashMap<Box<str>, u32>,
}

impl ChildrenIndex {
    pub(super) fn build(sessions: &[SessionInfo], row: &RowIndex) -> Self {
        let mut index = Self {
            first_child: vec![EMPTY_SLOT; sessions.len()],
            next_sibling: vec![EMPTY_SLOT; sessions.len()],
            orphans: HashMap::new(),
        };
        for i in 0..sessions.len() {
            index.link_parent(sessions, row, i);
        }
        index
    }

    /// Extends the adjacency index for rows appended at `start_idx..sessions.len()` after `row`
    /// already includes those rows and has `row.len() == sessions.len()`. Returns `false` if the
    /// index length does not match `start_idx`.
    pub(super) fn push_range(
        &mut self,
        sessions: &[SessionInfo],
        row: &RowIndex,
        start_idx: usize,
    ) -> bool {
        if self.first_child.len() != start_idx || self.next_sibling.len() != start_idx {
            return false;
        }
        resize_empty(&mut self.first_child, sessions.len());
        resize_empty(&mut self.next_sibling, sessions.len());
        // Adopt any waiting orphan lists before linking the newly pushed rows so a parent and
        // child arriving in the same batch combine without clobbering `first_child[i]`.
        if !self.orphans.is_empty() {
            for (i, s) in sessions.iter().enumerate().skip(start_idx) {
                if let Some(head) = self.orphans.remove(s.id.as_str()) {
                    self.first_child[i] = head;
                }
            }
            if self.orphans.is_empty() {
                self.orphans.shrink_to_fit();
            } else if self.orphans.capacity()
                > self.orphans.len().saturating_mul(2).saturating_add(32)
            {
                self.orphans.shrink_to(self.orphans.len().saturating_add(16));
            }
        }
        for i in start_idx..sessions.len() {
            self.link_parent(sessions, row, i);
        }
        true
    }

    fn link_parent(&mut self, sessions: &[SessionInfo], row: &RowIndex, i: usize) {
        let s = &sessions[i];
        let Some(pid) = s.parent.as_deref() else { return };
        if pid == s.id.as_str() {
            return;
        }
        let Ok(idx) = u32::try_from(i) else { return };
        if idx == EMPTY_SLOT {
            return;
        }
        match row.get(sessions, pid) {
            Some(p_idx) => {
                if let Some(head) = self.first_child.get_mut(p_idx as usize) {
                    self.next_sibling[i] = *head;
                    *head = idx;
                }
            }
            None => {
                if let Some(head) = self.orphans.get_mut(pid) {
                    self.next_sibling[i] = *head;
                    *head = idx;
                } else {
                    self.orphans.insert(Box::from(pid), idx);
                }
            }
        }
    }

    /// Writes the sorted row indices of all strict descendants of `ancestor_id` within
    /// [`MAX_DESCENDANT_DEPTH`] parent hops into `out`.
    pub(super) fn collect_descendants(
        &self,
        sessions: &[SessionInfo],
        row: &RowIndex,
        ancestor_id: &str,
        out: &mut Vec<usize>,
    ) {
        out.clear();
        let root_idx = row.get(sessions, ancestor_id);
        let first_head = match root_idx {
            Some(r) => self.first_child.get(r as usize).copied().unwrap_or(EMPTY_SLOT),
            None => self.orphans.get(ancestor_id).copied().unwrap_or(EMPTY_SLOT),
        };
        if first_head == EMPTY_SLOT {
            return;
        }
        // Each row has a unique ID and at most one parent, so the only edge that can revisit an
        // already-queued node is a cycle returning to `root_idx`.
        self.push_siblings(first_head, root_idx, out);
        let mut cursor = 0usize;
        for _ in 1..MAX_DESCENDANT_DEPTH {
            let level_end = out.len();
            if cursor == level_end {
                break;
            }
            while cursor < level_end {
                let u = out[cursor];
                cursor += 1;
                let head = self.first_child[u];
                if head != EMPTY_SLOT {
                    self.push_siblings(head, root_idx, out);
                }
            }
        }
        if out.len() > 1 {
            out.sort_unstable();
        }
    }

    #[inline]
    fn push_siblings(&self, mut cur: u32, root_idx: Option<u32>, out: &mut Vec<usize>) {
        while cur != EMPTY_SLOT {
            if root_idx != Some(cur) {
                out.push(cur as usize);
            }
            cur = self.next_sibling[cur as usize];
        }
    }

    #[inline]
    pub(super) fn heap_bytes(&self) -> usize {
        let mut total = self
            .first_child
            .capacity()
            .saturating_add(self.next_sibling.capacity())
            .saturating_mul(size_of::<u32>())
            .saturating_add(super::hashbrown_table_bytes::<Box<str>, u32>(
                self.orphans.capacity(),
            ));
        for k in self.orphans.keys() {
            total = total.saturating_add(k.len());
        }
        total
    }
}
