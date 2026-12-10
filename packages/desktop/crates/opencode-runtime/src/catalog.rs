//! Row lookup and family costs for a large session catalog. Plugin signals consult
//! both for every root on attachment; scanning the catalog per root is quadratic.

use std::cell::RefCell;
use std::collections::HashMap;
use std::sync::Arc;

use opencode_kit::model::SessionInfo;
use rune::Tracked;

/// Minimum session count that builds the indexed snapshot (below the 500-row root index page).
pub const THRESHOLD: usize = 128;

/// Maximum per-server snapshots retained in LRU order (most recently used at the tail).
const MAX_SERVERS: usize = 8;

#[derive(Default)]
pub struct Catalog(RefCell<Vec<Snapshot>>);

#[derive(Default)]
struct Snapshot {
    key: (u64, u64),
    costs_key: Option<(u64, u64)>,
    row: HashMap<Arc<str>, u32>,
    levels: HashMap<u32, Vec<f64>>,
    /// Only families with children need a sum, kept in the scalar path's depth/row order.
    total: HashMap<u32, f64>,
}

impl Snapshot {
    fn sync_rows(&mut self, sessions: &[SessionInfo], key: (u64, u64), is_new: bool) {
        if !is_new && self.key == key {
            return;
        }
        let same_ids = self.row.len() == sessions.len()
            && sessions.iter().enumerate().all(|(i, s)| {
                u32::try_from(i).ok().is_some_and(|idx| {
                    self.row
                        .get_key_value(s.id.as_str())
                        .is_some_and(|(k, &v)| v == idx && Arc::ptr_eq(k, s.id.as_arc()))
                })
            });
        if !same_ids {
            self.row.clear();
            if self.row.capacity() > sessions.len().saturating_mul(2).saturating_add(64) {
                self.row.shrink_to(sessions.len());
            }
            self.row.reserve(sessions.len());
            for (i, s) in sessions.iter().enumerate() {
                if let Ok(idx) = u32::try_from(i) {
                    self.row.entry(s.id.clone_arc()).or_insert(idx);
                }
            }
            if self.levels.len() > sessions.len() {
                self.levels.retain(|&idx, _| (idx as usize) < sessions.len());
            }
        }
        self.key = key;
        self.costs_key = None;
    }

    fn sync_costs(&mut self, sessions: &[SessionInfo], key: (u64, u64)) {
        if self.costs_key == Some(key) {
            return;
        }
        for v in self.levels.values_mut() {
            v.clear();
        }
        for s in sessions.iter().filter(|s| s.parent.is_some()) {
            let mut parent = s.parent.as_deref();
            for depth in 0..32 {
                let Some(&i) = parent.and_then(|p| self.row.get(p)) else { break };
                parent = sessions[i as usize].parent.as_deref();
                if parent.is_none() {
                    let sums = self.levels.entry(i).or_default();
                    if sums.len() <= depth {
                        sums.resize(depth + 1, 0.0);
                    }
                    sums[depth] += s.cost;
                    break;
                }
            }
        }
        self.total.clear();
        for (&i, depths) in &self.levels {
            if !depths.is_empty() {
                self.total.insert(i, depths.iter().fold(sessions[i as usize].cost, |sum, &v| sum + v));
            }
        }
        self.costs_key = Some(key);
    }
}

impl Catalog {
    fn with_snapshot_raw<R>(
        &self,
        sessions: &Tracked<Vec<SessionInfo>>,
        with_costs: bool,
        f: impl FnOnce(&[SessionInfo], &Snapshot) -> Option<R>,
    ) -> Option<R> {
        let raw = Tracked::untracked(sessions);
        let cell_id = Tracked::id(sessions);
        if raw.len() < THRESHOLD {
            self.0.borrow_mut().retain(|s| s.key.0 != cell_id);
            return None;
        }
        let key = (cell_id, Tracked::version(sessions));
        let mut slots = self.0.borrow_mut();
        let is_new = if let Some(pos) = slots.iter().rposition(|s| s.key.0 == cell_id) {
            if pos + 1 != slots.len() {
                slots[pos..].rotate_left(1);
            }
            false
        } else {
            if slots.len() >= MAX_SERVERS {
                slots.remove(0);
            }
            slots.push(Snapshot::default());
            true
        };
        let snap = slots.last_mut()?;
        snap.sync_rows(raw, key, is_new);
        if with_costs {
            snap.sync_costs(raw, key);
        }
        f(raw, snap)
    }

    /// Looks up `id`'s row index without computing family cost sums (tracked read on `sessions`).
    pub fn lookup_index(&self, sessions: &Tracked<Vec<SessionInfo>>, id: &str) -> Option<usize> {
        let _ = &**sessions;
        self.lookup_index_untracked(sessions, id)
    }

    /// Looks up `id`'s row index without computing family cost sums or subscribing the caller to
    /// raw `Tracked<Vec<SessionInfo>>` mutations.
    pub fn lookup_index_untracked(&self, sessions: &Tracked<Vec<SessionInfo>>, id: &str) -> Option<usize> {
        self.with_snapshot_raw(sessions, false, |_, snap| snap.row.get(id).map(|&i| i as usize))
    }

    /// Untracked read-only lookup when the row index for `(id, version)` is already warm.
    /// Returns `None` when cold, stale, or uninitialized `(0, 0)` so sweeps never rebuild `Catalog`.
    pub fn lookup_cached_index(&self, sessions: &Tracked<Vec<SessionInfo>>, id: &str) -> Option<Option<usize>> {
        let raw = Tracked::untracked(sessions);
        if raw.len() < THRESHOLD {
            return None;
        }
        let key = (Tracked::id(sessions), Tracked::version(sessions));
        if key == (0, 0) {
            return None;
        }
        let slots = self.0.borrow();
        let snap = slots.iter().rev().find(|s| s.key == key)?;
        Some(snap.row.get(id).map(|&i| i as usize))
    }

    pub fn lookup(&self, sessions: &Tracked<Vec<SessionInfo>>, id: &str) -> Option<(usize, f64)> {
        // Small lists stay linear; once the 500-row index lands, lookups and family costs are O(1).
        // A tracked read is intentional: a memo that uses this result must depend on the sessions.
        let _ = &**sessions;
        self.lookup_untracked(sessions, id)
    }

    /// Like [`Self::lookup`], without subscribing the enclosing Rune region to `sessions`.
    pub fn lookup_untracked(&self, sessions: &Tracked<Vec<SessionInfo>>, id: &str) -> Option<(usize, f64)> {
        self.with_snapshot_raw(sessions, true, |raw, snap| {
            let i = *snap.row.get(id)?;
            Some((i as usize, snap.total.get(&i).copied().unwrap_or(raw[i as usize].cost)))
        })
    }
}