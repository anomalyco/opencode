//! Row lookup and family costs for a large session catalog. Plugin signals consult
//! both for every root on attachment; scanning the catalog per root is quadratic.

use std::cell::RefCell;
use std::collections::VecDeque;
use std::hash::{DefaultHasher, Hash, Hasher};

use opencode_kit::model::SessionInfo;
use rune::Tracked;
use rustc_hash::{FxHashMap, FxHasher};

mod index;

use index::{ChildrenIndex, EMPTY_SLOT, RowIndex};

/// Minimum session count that builds the indexed snapshot (below the 500-row root index page).
pub const THRESHOLD: usize = 128;

/// Maximum per-server snapshots retained in LRU order (most recently used at the tail).
const MAX_SERVERS: usize = 8;

#[inline]
fn splitmix64(mut x: u64) -> u64 {
    x = x.wrapping_add(0x9e37_79b9_7f4a_7c15);
    x = (x ^ (x >> 30)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
    x = (x ^ (x >> 27)).wrapping_mul(0x94d0_49bb_1331_11eb);
    x ^ (x >> 31)
}

#[inline]
fn mix_cost_row(idx: usize, cost: f64) -> (u64, u64) {
    let bits = cost.to_bits();
    let slot = splitmix64((idx as u64).wrapping_add(1));
    (
        splitmix64(bits ^ slot),
        splitmix64(bits.wrapping_add(slot) ^ 0x517c_c1b7_2722_0a95),
    )
}

/// Zero-heap content fingerprint of the ordered `(id, parent, cost)` slice used to build
/// [`Snapshot::levels`] and [`Snapshot::total`].
#[derive(Clone, Copy, PartialEq, Eq)]
struct CostFingerprint {
    /// Independent 128-bit digest (`FxHasher`, SipHash-1-3) of `(len, (id, parent)...)`.
    topology: (u64, u64),
    /// Order-keyed 128-bit `(xor, wrapping_sum)` digest of `(idx, cost.to_bits())` so
    /// [`Snapshot::apply_cost_delta`] keeps it current in O(1) without storing per-row costs.
    costs: (u64, u64),
}

impl CostFingerprint {
    fn of(sessions: &[SessionInfo]) -> Self {
        let mut fx = FxHasher::default();
        let mut sip = DefaultHasher::new();
        sessions.len().hash(&mut fx);
        sessions.len().hash(&mut sip);
        let mut costs_xor = 0u64;
        let mut costs_sum = 0u64;
        for (i, s) in sessions.iter().enumerate() {
            let id = s.id.as_str();
            id.hash(&mut fx);
            id.hash(&mut sip);
            let parent = s.parent.as_deref();
            parent.hash(&mut fx);
            parent.hash(&mut sip);
            let (lo, hi) = mix_cost_row(i, s.cost);
            costs_xor ^= lo;
            costs_sum = costs_sum.wrapping_add(hi);
        }
        Self {
            topology: (fx.finish(), sip.finish()),
            costs: (costs_xor, costs_sum),
        }
    }

    #[inline]
    fn replace_cost(&mut self, idx: usize, old_cost: f64, new_cost: f64) {
        let (old_lo, old_hi) = mix_cost_row(idx, old_cost);
        let (new_lo, new_hi) = mix_cost_row(idx, new_cost);
        self.costs.0 ^= old_lo ^ new_lo;
        self.costs.1 = self.costs.1.wrapping_sub(old_hi).wrapping_add(new_hi);
    }
}

/// Explicit validity state of [`Snapshot::levels`] and [`Snapshot::total`].
#[derive(Clone, Copy, Default)]
enum CostsState {
    /// Family sums are unbuilt, invalidated, or trimmed via [`Snapshot::clear_costs`].
    #[default]
    Cold,
    /// Valid for `key` with no `parent` links anywhere in `sessions` (`levels` and `total` are
    /// empty), skipping digest work when every row is a root.
    AllRoots { key: (u64, u64) },
    /// Valid for `key` across rows whose ordered `(id, parent, cost)` bits match `fp`.
    Warm {
        key: (u64, u64),
        fp: CostFingerprint,
    },
}

impl CostsState {
    #[inline]
    fn has_key(self, cost_key: (u64, u64)) -> bool {
        matches!(self, Self::AllRoots { key } | Self::Warm { key, .. } if key == cost_key)
    }
}

/// Per-root family depth-sum accumulator: depths `0..2` stay inline with zero heap `Vec`s,
/// spilling to `Vec<f64>` only for nesting depths `>= 2` (grandchild's child and deeper).
enum LevelAcc {
    Inline(u8, [f64; 2]),
    Spill(Vec<f64>),
}

impl Default for LevelAcc {
    #[inline]
    fn default() -> Self {
        Self::Inline(0, [0.0; 2])
    }
}

impl LevelAcc {
    #[inline]
    fn as_slice(&self) -> &[f64] {
        match self {
            Self::Inline(len, arr) => &arr[..usize::from(*len).min(2)],
            Self::Spill(v) => v.as_slice(),
        }
    }

    #[inline]
    fn is_empty(&self) -> bool {
        self.as_slice().is_empty()
    }

    #[inline]
    fn clear(&mut self) {
        match self {
            Self::Inline(len, arr) => {
                *len = 0;
                *arr = [0.0; 2];
            }
            Self::Spill(v) => v.clear(),
        }
    }

    #[inline]
    fn add_at(&mut self, depth: usize, amount: f64) {
        match self {
            Self::Inline(len, arr) if depth < 2 => {
                if usize::from(*len) <= depth {
                    *len = (depth + 1) as u8;
                }
                arr[depth] += amount;
            }
            Self::Inline(len, arr) => {
                let mut v = Vec::with_capacity(depth + 1);
                v.extend_from_slice(&arr[..usize::from(*len).min(2)]);
                v.resize(depth + 1, 0.0);
                v[depth] += amount;
                *self = Self::Spill(v);
            }
            Self::Spill(v) => {
                if v.len() <= depth {
                    v.resize(depth + 1, 0.0);
                }
                v[depth] += amount;
            }
        }
    }

    #[inline]
    fn apply_delta_at(&mut self, depth: usize, delta: f64) -> bool {
        let cur = self.as_slice().get(depth).copied().unwrap_or(0.0);
        let next = cur + delta;
        if !next.is_finite() || next < 0.0 {
            return false;
        }
        match self {
            Self::Inline(len, arr) if depth < 2 => {
                if usize::from(*len) <= depth {
                    *len = (depth + 1) as u8;
                }
                arr[depth] = next;
            }
            Self::Inline(len, arr) => {
                let mut v = Vec::with_capacity(depth + 1);
                v.extend_from_slice(&arr[..usize::from(*len).min(2)]);
                v.resize(depth + 1, 0.0);
                v[depth] = next;
                *self = Self::Spill(v);
            }
            Self::Spill(v) => {
                if v.len() <= depth {
                    v.resize(depth + 1, 0.0);
                }
                v[depth] = next;
            }
        }
        true
    }

    /// Demotes a spilled vector back to inline storage once deep descendants have been pruned.
    #[inline]
    fn compact_if_shallow(&mut self) {
        if let Self::Spill(v) = self
            && v.len() <= 2
        {
            let mut arr = [0.0; 2];
            for (dst, &src) in arr.iter_mut().zip(v.iter()) {
                *dst = src;
            }
            *self = Self::Inline(v.len() as u8, arr);
        }
    }

    #[inline]
    fn fold_total(&self, root_cost: f64) -> f64 {
        self.as_slice().iter().fold(root_cost, |sum, &v| sum + v)
    }

    #[inline]
    fn heap_bytes(&self) -> usize {
        match self {
            Self::Inline(_, _) => 0,
            Self::Spill(v) => v.capacity().saturating_mul(size_of::<f64>()),
        }
    }
}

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

/// Describes one or more rows appended at `start_idx..sessions.len()` (with unchanged `id` and
/// `parent` across `0..start_idx`) for [`Catalog::note_push`].
#[derive(Clone, Copy, Debug)]
pub struct RowPush {
    pub start_idx: usize,
    pub before_ver: u64,
    pub before_lineage_epoch: (u64, u64),
    pub after_epochs: CatalogEpochs,
}

#[derive(Default)]
pub struct Catalog(RefCell<VecDeque<Snapshot>>);

#[derive(Default)]
struct Snapshot {
    key: (u64, u64),
    row_len: usize,
    lineage_key: Option<(u64, u64)>,
    costs_state: CostsState,
    row: RowIndex,
    children: Option<Box<ChildrenIndex>>,
    levels: FxHashMap<u32, LevelAcc>,
    /// Only families with children need a sum, kept in the scalar path's depth/row order.
    total: FxHashMap<u32, f64>,
}

impl Snapshot {
    fn sync_rows(
        &mut self,
        sessions: &[SessionInfo],
        key: (u64, u64),
        lineage: Option<(u64, u64)>,
        cost_key: Option<(u64, u64)>,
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
                u32::try_from(i)
                    .ok()
                    .filter(|&idx| idx != EMPTY_SLOT)
                    .is_some_and(|idx| self.row.get(sessions, s.id.as_str()) == Some(idx))
            });
        if !same_ids {
            self.row.rebuild(sessions);
            if self.levels.len() > sessions.len() {
                self.levels.retain(|&idx, _| (idx as usize) < sessions.len());
            }
            self.costs_state = CostsState::Cold;
        } else if !is_new
            && key != (0, 0)
            && let Some(ck) = cost_key
        {
            self.costs_state = match self.costs_state {
                CostsState::AllRoots { .. } if sessions.iter().all(|s| s.parent.is_none()) => {
                    CostsState::AllRoots { key: ck }
                }
                CostsState::Warm { fp, .. } if CostFingerprint::of(sessions) == fp => {
                    CostsState::Warm { key: ck, fp }
                }
                _ => CostsState::Cold,
            };
        } else {
            self.costs_state = CostsState::Cold;
        }
        self.children = None;
        self.key = key;
        self.row_len = sessions.len();
        self.lineage_key = lineage;
    }

    fn sync_costs(&mut self, sessions: &[SessionInfo], cost_key: Option<(u64, u64)>) {
        if let Some(ck) = cost_key
            && self.costs_state.has_key(ck)
        {
            return;
        }
        for v in self.levels.values_mut() {
            v.clear();
        }
        let mut has_parent = false;
        for s in sessions.iter().filter(|s| s.parent.is_some()) {
            has_parent = true;
            let mut parent = s.parent.as_deref();
            for depth in 0..32 {
                let Some(i) = parent.and_then(|p| self.row.get(sessions, p)) else { break };
                parent = sessions[i as usize].parent.as_deref();
                if parent.is_none() {
                    self.levels.entry(i).or_default().add_at(depth, s.cost);
                    break;
                }
            }
        }
        self.levels.retain(|_, depths| {
            depths.compact_if_shallow();
            !depths.is_empty()
        });
        if self.levels.capacity() > self.levels.len().saturating_mul(2).saturating_add(32) {
            self.levels.shrink_to(self.levels.len().saturating_add(16));
        }
        self.total.clear();
        for (&i, depths) in &self.levels {
            self.total.insert(i, depths.fold_total(sessions[i as usize].cost));
        }
        if self.total.capacity() > self.total.len().saturating_mul(2).saturating_add(32) {
            self.total.shrink_to(self.total.len().saturating_add(16));
        }
        self.costs_state = match cost_key {
            Some(key) if !has_parent => CostsState::AllRoots { key },
            Some(key) => CostsState::Warm {
                key,
                fp: CostFingerprint::of(sessions),
            },
            None => CostsState::Cold,
        };
    }

    fn apply_cost_delta(&mut self, raw: &[SessionInfo], cell_id: u64, change: CostDelta) {
        let delta = change.new_cost - change.old_cost;
        if !change.old_cost.is_finite() || !change.new_cost.is_finite() || !delta.is_finite() {
            self.costs_state = CostsState::Cold;
            return;
        }
        let Ok(idx_u32) = u32::try_from(change.idx) else {
            self.costs_state = CostsState::Cold;
            return;
        };
        if raw[change.idx].parent.is_none() {
            if let Some(depths) = self.levels.get(&idx_u32)
                && !depths.is_empty()
            {
                self.total.insert(idx_u32, depths.fold_total(change.new_cost));
            }
        } else {
            if matches!(self.costs_state, CostsState::AllRoots { .. }) {
                self.costs_state = CostsState::Cold;
                return;
            }
            let mut parent = raw[change.idx].parent.as_deref();
            for depth in 0..32 {
                let Some(root_idx) = parent.and_then(|p| self.row.get(raw, p)) else { break };
                let Some(root_row) = raw.get(root_idx as usize) else {
                    self.costs_state = CostsState::Cold;
                    return;
                };
                parent = root_row.parent.as_deref();
                if parent.is_none() {
                    let sums = self.levels.entry(root_idx).or_default();
                    if !sums.apply_delta_at(depth, delta) {
                        self.costs_state = CostsState::Cold;
                        return;
                    }
                    self.total.insert(root_idx, sums.fold_total(root_row.cost));
                    break;
                }
            }
        }
        let next_key = (change.after_epochs.cost.0 == cell_id).then_some(change.after_epochs.cost);
        self.costs_state = match (self.costs_state, next_key) {
            (CostsState::AllRoots { .. }, Some(key)) => CostsState::AllRoots { key },
            (CostsState::Warm { mut fp, .. }, Some(key)) => {
                fp.replace_cost(change.idx, change.old_cost, change.new_cost);
                CostsState::Warm { key, fp }
            }
            _ => CostsState::Cold,
        };
    }

    #[inline]
    fn has_costs(&self) -> bool {
        self.children.is_some()
            || !self.levels.is_empty()
            || self.levels.capacity() > 0
            || !self.total.is_empty()
            || self.total.capacity() > 0
    }

    fn clear_costs(&mut self) {
        self.children = None;
        self.levels.clear();
        self.levels.shrink_to_fit();
        self.total.clear();
        self.total.shrink_to_fit();
        self.costs_state = CostsState::Cold;
    }
}

impl Catalog {
    fn with_snapshot_raw<R>(
        &self,
        sessions: &Tracked<Vec<SessionInfo>>,
        epochs: CatalogEpochs,
        with_costs: bool,
        f: impl FnOnce(&[SessionInfo], &mut Snapshot) -> Option<R>,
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
        snap.sync_rows(raw, key, lineage, cost_key, is_new);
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
        self.with_snapshot_raw(sessions, epochs, false, |raw, snap| {
            snap.row.get(raw, id).map(|i| i as usize)
        })
    }

    /// Fills `out` with the sorted row indices of every strict descendant of `ancestor_id` within
    /// 31 parent hops (matching `ancestors(id).take(32)`) using a lazily built parent-to-children
    /// adjacency index. Returns `true` when answered from the index, or `false` below
    /// [`THRESHOLD`], when uninitialized `(0, 0)`, or when `sessions` contains duplicate IDs (in
    /// which case `out` is cleared so the caller can fall back to a linear scan).
    pub fn descendants_into(
        &self,
        sessions: &Tracked<Vec<SessionInfo>>,
        ancestor_id: &str,
        epochs: CatalogEpochs,
        out: &mut Vec<usize>,
    ) -> bool {
        out.clear();
        if (Tracked::id(sessions), Tracked::version(sessions)) == (0, 0) {
            return false;
        }
        self.with_snapshot_raw(sessions, epochs, false, |raw, snap| {
            if snap.row.len() != raw.len() {
                snap.children = None;
                return None;
            }
            let row = &snap.row;
            let children = snap
                .children
                .get_or_insert_with(|| Box::new(ChildrenIndex::build(raw, row)));
            children.collect_descendants(raw, row, ancestor_id, out);
            Some(())
        })
        .is_some()
    }

    /// Incrementally extends a warm snapshot after appending rows at
    /// `change.start_idx..sessions.len()` with unchanged `id` and `parent` across
    /// `0..change.start_idx`, keeping `RowIndex` and a warm `ChildrenIndex` current without an
    /// `O(N)` rebuild. Falls back to a lazy rebuild on the next read when the snapshot is cold or
    /// mismatched, and always marks family cost sums `Cold`.
    pub fn note_push(&self, sessions: &Tracked<Vec<SessionInfo>>, change: RowPush) {
        let raw = Tracked::untracked(sessions);
        if raw.len() < THRESHOLD || change.start_idx >= raw.len() {
            return;
        }
        let cell_id = Tracked::id(sessions);
        let after_ver = Tracked::version(sessions);
        if (cell_id, after_ver) == (0, 0) {
            return;
        }
        let mut slots = self.0.borrow_mut();
        let Some(snap) = slots.iter_mut().rev().find(|s| s.key.0 == cell_id && s.key != (0, 0))
        else {
            return;
        };
        let rows_warm = snap.row_len == change.start_idx
            && (snap.key == (cell_id, change.before_ver)
                || (change.before_lineage_epoch.0 == cell_id
                    && snap.lineage_key == Some(change.before_lineage_epoch)));
        if !rows_warm {
            return;
        }
        snap.row.push_range(raw, change.start_idx);
        let keep_children = snap.row.len() == raw.len()
            && snap
                .children
                .as_mut()
                .is_none_or(|c| c.push_range(raw, &snap.row, change.start_idx));
        if !keep_children {
            snap.children = None;
        }
        snap.costs_state = CostsState::Cold;
        snap.key = (cell_id, after_ver);
        snap.row_len = raw.len();
        snap.lineage_key = (change.after_epochs.lineage.0 == cell_id)
            .then_some(change.after_epochs.lineage);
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
        Some(snap.row.get(raw, id).map(|i| i as usize))
    }

    /// Looks up `id`'s row index and family cost sum using narrow lineage/cost epochs to avoid
    /// O(N) rebuilds on metadata-only and incremental `.cost` writes (tracked read on `sessions`).
    pub fn lookup(
        &self,
        sessions: &Tracked<Vec<SessionInfo>>,
        id: &str,
        epochs: CatalogEpochs,
    ) -> Option<(usize, f64)> {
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
            let i = snap.row.get(raw, id)?;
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
        let Some(snap) = slots.iter_mut().rev().find(|s| s.key.0 == cell_id && s.key != (0, 0))
        else {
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
            && snap.costs_state.has_key(change.before_cost_epoch);
        if !costs_warm {
            snap.costs_state = CostsState::Cold;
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

    /// Untracked pre-check whether any parked (non-`active_cell`) snapshot still holds derived
    /// caches (family-cost maps `levels` / `total` or the lazy `children` adjacency index).
    pub fn has_parked_costs(&self, active_cell: u64) -> bool {
        let Ok(slots) = self.0.try_borrow() else { return false };
        slots.iter().any(|s| s.key.0 != active_cell && s.has_costs())
    }

    /// Clears and shrinks derived caches (`levels`, `total`, and the lazy `children` adjacency
    /// index) on every non-`active_cell` snapshot while keeping `row` (`RowIndex`) warm for O(1)
    /// lookups without requiring `&mut self` (so callers holding an untracked `Slot<Catalog>` never
    /// bump `Tracked` versions). Returns the number of trimmed snapshots.
    pub fn trim_parked_costs(&self, active_cell: u64) -> usize {
        let Ok(mut slots) = self.0.try_borrow_mut() else { return 0 };
        let mut trimmed = 0usize;
        for snap in slots.iter_mut() {
            if snap.key.0 != active_cell && snap.has_costs() {
                snap.clear_costs();
                trimmed += 1;
            }
        }
        trimmed
    }

    /// Approximate heap bytes retained across all cached server snapshots.
    pub fn estimated_bytes(&self) -> usize {
        let Ok(slots) = self.0.try_borrow() else { return 0 };
        let mut total = slots.capacity().saturating_mul(size_of::<Snapshot>());
        for snap in slots.iter() {
            let children_bytes = snap
                .children
                .as_deref()
                .map_or(0, |c| size_of::<ChildrenIndex>().saturating_add(c.heap_bytes()));
            total = total
                .saturating_add(snap.row.heap_bytes())
                .saturating_add(children_bytes)
                .saturating_add(hashbrown_table_bytes::<u32, LevelAcc>(snap.levels.capacity()))
                .saturating_add(hashbrown_table_bytes::<u32, f64>(snap.total.capacity()));
            for v in snap.levels.values() {
                total = total.saturating_add(v.heap_bytes());
            }
        }
        total
    }
}

/// Approximate heap allocation of a `hashbrown` table with `cap` usable entries
/// (`buckets = ceil(cap * 8 / 7)` power-of-two slots of `(K, V)` + 1 control byte + 16 B SIMD tail).
#[inline]
fn hashbrown_table_bytes<K, V>(cap: usize) -> usize {
    if cap == 0 {
        return 0;
    }
    let buckets = cap
        .saturating_mul(8)
        .saturating_add(6)
        .saturating_div(7)
        .max(4)
        .next_power_of_two();
    buckets
        .saturating_mul(size_of::<(K, V)>().saturating_add(1))
        .saturating_add(16)
}
