//! Row lookup and family costs for a large session catalog. Plugin signals consult
//! both for every root on attachment; scanning the catalog per root is quadratic.

use std::cell::RefCell;
use std::collections::HashMap;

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
    key: (u32, u64),
    costs_key: Option<(u32, u64)>,
    row: HashMap<String, usize>,
    levels: HashMap<usize, Vec<f64>>,
    /// Only families with children need a sum, kept in the scalar path's depth/row order.
    total: HashMap<usize, f64>,
}

impl Snapshot {
    fn sync_rows(&mut self, sessions: &[SessionInfo], key: (u32, u64), is_new: bool) {
        if !is_new && self.key == key {
            return;
        }
        let same_ids = self.row.len() == sessions.len()
            && sessions.iter().enumerate().all(|(i, s)| self.row.get(s.id.as_str()) == Some(&i));
        if !same_ids {
            self.row.clear();
            self.row.reserve(sessions.len());
            for (i, s) in sessions.iter().enumerate() {
                self.row.entry(s.id.clone()).or_insert(i);
            }
            if self.levels.len() > sessions.len() {
                self.levels.retain(|&idx, _| idx < sessions.len());
            }
        }
        self.key = key;
        self.costs_key = None;
    }

    fn sync_costs(&mut self, sessions: &[SessionInfo], key: (u32, u64)) {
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
                parent = sessions[i].parent.as_deref();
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
                self.total.insert(i, depths.iter().fold(sessions[i].cost, |sum, &v| sum + v));
            }
        }
        self.costs_key = Some(key);
    }
}

impl Catalog {
    fn with_snapshot<R>(
        &self,
        sessions: &Tracked<Vec<SessionInfo>>,
        with_costs: bool,
        f: impl FnOnce(&Snapshot) -> Option<R>,
    ) -> Option<R> {
        let cell_id = Tracked::id(sessions);
        if sessions.len() < THRESHOLD {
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
        snap.sync_rows(sessions, key, is_new);
        if with_costs {
            snap.sync_costs(sessions, key);
        }
        f(snap)
    }

    /// Looks up `id`'s row index without computing family cost sums (tracked read on `sessions`).
    pub fn lookup_index(&self, sessions: &Tracked<Vec<SessionInfo>>, id: &str) -> Option<usize> {
        self.with_snapshot(sessions, false, |snap| snap.row.get(id).copied())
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
        Some(snap.row.get(id).copied())
    }

    pub fn lookup(&self, sessions: &Tracked<Vec<SessionInfo>>, id: &str) -> Option<(usize, f64)> {
        // Small lists stay linear; once the 500-row index lands, lookups and family costs are O(1).
        // A tracked read is intentional: a memo that uses this result must depend on the sessions.
        self.with_snapshot(sessions, true, |snap| {
            let i = *snap.row.get(id)?;
            Some((i, snap.total.get(&i).copied().unwrap_or(sessions[i].cost)))
        })
    }
}