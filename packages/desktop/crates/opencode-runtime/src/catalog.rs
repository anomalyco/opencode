//! Row lookup and family costs for a large session catalog. Plugin signals consult
//! both for every root on attachment; scanning the catalog per root is quadratic.

use std::cell::RefCell;
use std::collections::VecDeque;
use std::sync::Arc;

use opencode_kit::model::SessionInfo;
use rune::Tracked;
use rustc_hash::FxHashMap;

/// Minimum session count that builds the indexed snapshot (below the 500-row root index page).
pub const THRESHOLD: usize = 128;

/// Maximum per-server snapshots retained in LRU order (most recently used at the tail).
const MAX_SERVERS: usize = 8;

/// Narrow mutation epochs for [`Catalog`] so metadata-only and `.cost`-only writes avoid O(N)
/// row verification and family-cost rebuilds.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct CatalogEpochs {
    /// Advances whenever a session is inserted, removed, reordered, reparented, or changes `id`
    /// or `directory` (or on any un-instrumented mutation).
    pub lineage: (u64, u64),
    /// Advances whenever `lineage` or any session's `.cost` changes (or on any un-instrumented
    /// mutation).
    pub cost: (u64, u64),
}

/// Describes an in-place `.cost` update at `idx` for [`Catalog::note_cost_delta`].
#[derive(Clone, Copy, Debug)]
pub struct CostDelta {
    pub idx: usize,
    pub old_cost: f64,
    pub new_cost: f64,
    pub before_ver: u64,
    pub before_cost_epoch: (u64, u64),
    pub after_epochs: CatalogEpochs,
}

#[derive(Default)]
pub struct Catalog(RefCell<VecDeque<Snapshot>>);

#[derive(Default)]
struct Snapshot {
    key: (u64, u64),
    row_len: usize,
    lineage_key: Option<(u64, u64)>,
    costs_key: Option<(u64, u64)>,
    row: FxHashMap<Arc<str>, u32>,
    levels: FxHashMap<u32, Vec<f64>>,
    /// Only families with children need a sum, kept in the scalar path's depth/row order.
    total: FxHashMap<u32, f64>,
}

impl Snapshot {
    fn sync_rows(
        &mut self,
        sessions: &[SessionInfo],
        key: (u64, u64),
        lineage: Option<(u64, u64)>,
        is_new: bool,
    ) {
        if !is_new && self.key == key {
            if self.lineage_key.is_none() && lineage.is_some() {
                self.lineage_key = lineage;
            }
            return;
        }
        if !is_new
            && key != (0, 0)
            && lineage.is_some()
            && self.lineage_key == lineage
            && self.row_len == sessions.len()
        {
            self.key = key;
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
        self.row_len = sessions.len();
        self.lineage_key = lineage;
        self.costs_key = None;
    }

    fn sync_costs(&mut self, sessions: &[SessionInfo], cost_key: Option<(u64, u64)>) {
        if cost_key.is_some() && self.costs_key == cost_key {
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
        self.costs_key = cost_key;
    }

    fn apply_cost_delta(&mut self, raw: &[SessionInfo], cell_id: u64, change: CostDelta) {
        let delta = change.new_cost - change.old_cost;
        if !change.old_cost.is_finite() || !change.new_cost.is_finite() || !delta.is_finite() {
            self.costs_key = None;
            return;
        }
        let Ok(idx_u32) = u32::try_from(change.idx) else {
            self.costs_key = None;
            return;
        };
        if raw[change.idx].parent.is_none() {
            if let Some(depths) = self.levels.get(&idx_u32)
                && !depths.is_empty()
            {
                let root_total = depths.iter().fold(change.new_cost, |sum, &v| sum + v);
                self.total.insert(idx_u32, root_total);
            }
        } else {
            let mut parent = raw[change.idx].parent.as_deref();
            for depth in 0..32 {
                let Some(&root_idx) = parent.and_then(|p| self.row.get(p)) else { break };
                let Some(root_row) = raw.get(root_idx as usize) else {
                    self.costs_key = None;
                    return;
                };
                parent = root_row.parent.as_deref();
                if parent.is_none() {
                    let sums = self.levels.entry(root_idx).or_default();
                    if sums.len() <= depth {
                        sums.resize(depth + 1, 0.0);
                    }
                    let next_depth_sum = sums[depth] + delta;
                    if !next_depth_sum.is_finite() || next_depth_sum < 0.0 {
                        self.costs_key = None;
                        return;
                    }
                    sums[depth] = next_depth_sum;
                    let root_total = sums.iter().fold(root_row.cost, |sum, &v| sum + v);
                    self.total.insert(root_idx, root_total);
                    break;
                }
            }
        }
        self.costs_key = (change.after_epochs.cost.0 == cell_id).then_some(change.after_epochs.cost);
    }
}

impl Catalog {
    fn with_snapshot_raw<R>(
        &self,
        sessions: &Tracked<Vec<SessionInfo>>,
        epochs: CatalogEpochs,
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
        let lineage = (epochs.lineage.0 == cell_id).then_some(epochs.lineage);
        let cost_key = (epochs.cost.0 == cell_id).then_some(epochs.cost);
        let mut slots = self.0.borrow_mut();
        let is_new = if let Some(pos) = slots.iter().rposition(|s| s.key.0 == cell_id) {
            if pos + 1 != slots.len()
                && let Some(existing) = slots.remove(pos)
            {
                slots.push_back(existing);
            }
            false
        } else {
            if slots.len() >= MAX_SERVERS {
                slots.pop_front();
            }
            slots.push_back(Snapshot::default());
            true
        };
        let snap = slots.back_mut()?;
        snap.sync_rows(raw, key, lineage, is_new);
        if with_costs {
            snap.sync_costs(raw, cost_key);
        }
        f(raw, snap)
    }

    /// Looks up `id`'s row index without computing family cost sums or subscribing the caller to
    /// raw `Tracked<Vec<SessionInfo>>` mutations, using narrow lineage/cost epochs to skip O(N)
    /// row verification on metadata-only and `.cost` writes.
    pub fn lookup_index_untracked(
        &self,
        sessions: &Tracked<Vec<SessionInfo>>,
        id: &str,
        epochs: CatalogEpochs,
    ) -> Option<usize> {
        self.with_snapshot_raw(sessions, epochs, false, |_, snap| snap.row.get(id).map(|&i| i as usize))
    }

    /// Untracked read-only lookup when the row index for `(id, version)` or `(lineage, len)` is
    /// already warm. Returns `None` when cold, stale, or uninitialized `(0, 0)` so sweeps never
    /// rebuild `Catalog`.
    pub fn lookup_cached_index(
        &self,
        sessions: &Tracked<Vec<SessionInfo>>,
        id: &str,
        lineage: (u64, u64),
    ) -> Option<Option<usize>> {
        let raw = Tracked::untracked(sessions);
        if raw.len() < THRESHOLD {
            return None;
        }
        let cell_id = Tracked::id(sessions);
        let key = (cell_id, Tracked::version(sessions));
        if key == (0, 0) {
            return None;
        }
        let lineage_ok = lineage.0 == cell_id;
        let slots = self.0.borrow();
        let snap = slots.iter().rev().find(|s| {
            s.key == key || (lineage_ok && s.lineage_key == Some(lineage) && s.row_len == raw.len())
        })?;
        Some(snap.row.get(id).map(|&i| i as usize))
    }

    /// Looks up `id`'s row index and family cost sum using narrow lineage/cost epochs to avoid
    /// O(N) rebuilds on metadata-only and incremental `.cost` writes (tracked read on `sessions`).
    pub fn lookup(&self, sessions: &Tracked<Vec<SessionInfo>>, id: &str, epochs: CatalogEpochs) -> Option<(usize, f64)> {
        // Small lists stay linear; once the 500-row index lands, lookups and family costs are O(1).
        // A tracked read is intentional: a memo that uses this result must depend on the sessions.
        let _ = &**sessions;
        self.lookup_untracked(sessions, id, epochs)
    }

    /// Like [`Self::lookup`], without subscribing the enclosing Rune region to `sessions`.
    pub fn lookup_untracked(
        &self,
        sessions: &Tracked<Vec<SessionInfo>>,
        id: &str,
        epochs: CatalogEpochs,
    ) -> Option<(usize, f64)> {
        self.with_snapshot_raw(sessions, epochs, true, |raw, snap| {
            let i = *snap.row.get(id)?;
            Some((i as usize, snap.total.get(&i).copied().unwrap_or(raw[i as usize].cost)))
        })
    }

    /// Incrementally updates a warm snapshot after an in-place `sessions[idx].cost` write (with
    /// unchanged row layout and parent topology), keeping family cost updates `O(depth)` instead
    /// of rebuilding in `O(N)` during streaming.
    pub fn note_cost_delta(&self, sessions: &Tracked<Vec<SessionInfo>>, change: CostDelta) {
        let raw = Tracked::untracked(sessions);
        if raw.len() < THRESHOLD || change.idx >= raw.len() {
            return;
        }
        let cell_id = Tracked::id(sessions);
        let after_ver = Tracked::version(sessions);
        if (cell_id, after_ver) == (0, 0) {
            return;
        }
        let mut slots = self.0.borrow_mut();
        let Some(snap) = slots.iter_mut().rev().find(|s| s.key.0 == cell_id && s.key != (0, 0)) else {
            return;
        };
        let rows_warm = snap.row_len == raw.len()
            && (snap.key == (cell_id, change.before_ver)
                || (change.after_epochs.lineage.0 == cell_id
                    && snap.lineage_key == Some(change.after_epochs.lineage)));
        if !rows_warm {
            return;
        }
        snap.key = (cell_id, after_ver);
        if change.after_epochs.lineage.0 == cell_id {
            snap.lineage_key = Some(change.after_epochs.lineage);
        }
        let costs_warm = change.before_cost_epoch.0 == cell_id
            && snap.costs_key == Some(change.before_cost_epoch);
        if !costs_warm {
            snap.costs_key = None;
            return;
        }
        snap.apply_cost_delta(raw, cell_id, change);
    }

    /// Untracked pre-check whether any cached per-server snapshot belongs to a session cell not
    /// in `keep_cells` (or the outer snapshot vector retains excess capacity while empty).
    pub fn has_inactive(&self, keep_cells: &[u64]) -> bool {
        let Ok(slots) = self.0.try_borrow() else { return false };
        slots.iter().any(|s| !keep_cells.contains(&s.key.0))
            || (slots.is_empty() && slots.capacity() > 0)
    }

    /// Drops cached snapshots whose `Tracked<Vec<SessionInfo>>` cell ID is not in `keep_cells`
    /// and shrinks excess outer deque capacity without requiring `&mut self` (so callers holding
    /// an untracked `Slot<Catalog>` reference never bump its `Tracked` version). Returns the
    /// number of dropped server snapshots.
    pub fn prune_inactive(&self, keep_cells: &[u64]) -> usize {
        let Ok(mut slots) = self.0.try_borrow_mut() else { return 0 };
        let before = slots.len();
        slots.retain(|s| keep_cells.contains(&s.key.0));
        let len = slots.len();
        if len == 0 {
            slots.shrink_to_fit();
        } else if slots.capacity() > len.saturating_mul(2).max(2) {
            slots.shrink_to(len.max(2));
        }
        before.saturating_sub(len)
    }

    /// Approximate heap bytes retained across all cached server snapshots (excluding shared
    /// `Arc<str>` session ID payloads owned by `SessionInfo`).
    pub fn estimated_bytes(&self) -> usize {
        let Ok(slots) = self.0.try_borrow() else { return 0 };
        let mut total = slots.capacity().saturating_mul(size_of::<Snapshot>());
        for snap in slots.iter() {
            total = total
                .saturating_add(
                    snap.row
                        .capacity()
                        .saturating_mul(size_of::<Arc<str>>() + size_of::<u32>() + 1),
                )
                .saturating_add(
                    snap.levels
                        .capacity()
                        .saturating_mul(size_of::<u32>() + size_of::<Vec<f64>>() + 1),
                )
                .saturating_add(
                    snap.total
                        .capacity()
                        .saturating_mul(size_of::<u32>() + size_of::<f64>() + 1),
                );
            for v in snap.levels.values() {
                total = total.saturating_add(v.capacity().saturating_mul(size_of::<f64>()));
            }
        }
        total
    }
}
