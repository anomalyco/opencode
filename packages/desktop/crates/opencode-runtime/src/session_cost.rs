//! Narrow per-cell session epoch tracking, family cost summing, child-list merging, usage
//! updates, and exhaustive [`SessionInfo`] equality shared across OpenCode Rune hosts.
//!
//! Matches Desktop's `session.cost` (`client/src/solid/data.ts`): a subagent's session reports
//! its own server total, and a root reports its own plus every session of its family the host
//! currently holds.

use std::cell::RefCell;
use std::collections::{HashMap, HashSet};

use opencode_kit::model::{SessionInfo, SharedStr};
use rune::Tracked;

use crate::catalog::{Catalog, CatalogEpochs, CostDelta, RowPush, THRESHOLD};
use crate::recent_page::{Page, reserve_sessions_for_push, shrink_sessions_vec};

/// Bounded per-cell capacity for UI-thread-shared bump counters across active windows and servers.
const MAX_TRACKED_CELLS: usize = 128;

/// Per-`Tracked::id(&sessions)` counter of ignored mutation deltas so narrow epochs advance
/// only on relevant writes and conservatively advance on any un-instrumented write.
pub struct BumpCounter(RefCell<Vec<(u64, u64, u64)>>);

impl BumpCounter {
    pub const fn new() -> Self {
        Self(RefCell::new(Vec::new()))
    }

    pub fn record(&self, id: u64, before: u64, after: u64) {
        let delta = after.wrapping_sub(before);
        if delta == 0 {
            return;
        }
        let mut entries = self.0.borrow_mut();
        if let Some(pos) = entries.iter().position(|(cid, _, _)| *cid == id) {
            let (_, last_ver, bumps) = &mut entries[pos];
            if before < *last_ver {
                entries.swap_remove(pos);
            } else {
                *last_ver = after;
                *bumps = bumps.wrapping_add(delta);
            }
        } else {
            if entries.len() >= MAX_TRACKED_CELLS {
                entries.remove(0);
            }
            entries.push((id, after, delta));
        }
    }

    pub fn effective(&self, id: u64, ver: u64) -> (u64, u64) {
        let stale_pos = {
            let entries = self.0.borrow();
            let Some(pos) = entries.iter().position(|(cid, _, _)| *cid == id) else {
                return (id, ver);
            };
            let (_, last_ver, bumps) = entries[pos];
            if ver >= last_ver {
                return (id, ver.wrapping_sub(bumps));
            }
            pos
        };
        self.0.borrow_mut().swap_remove(stale_pos);
        (id, ver)
    }
}

/// UI-thread-shared per-`Tracked::id(&sessions)` accumulators of narrow mutation kinds so consumers
/// that ignore `.cost` (`structural_version`), ignore non-lineage metadata (`lineage_version`), or
/// care only about lineage + `.cost` (`cost_version`) stay warm during streaming across all
/// sibling windows and parked server halves.
pub struct SharedCostBumps {
    cost_only: BumpCounter,
    non_lineage: BumpCounter,
    non_cost_lineage: BumpCounter,
}

impl Default for SharedCostBumps {
    fn default() -> Self {
        Self::new()
    }
}

impl SharedCostBumps {
    pub const fn new() -> Self {
        Self {
            cost_only: BumpCounter::new(),
            non_lineage: BumpCounter::new(),
            non_cost_lineage: BumpCounter::new(),
        }
    }

    pub fn record_cost_only(&self, id: u64, before: u64, after: u64) {
        self.cost_only.record(id, before, after);
        self.non_lineage.record(id, before, after);
    }

    pub fn record_non_lineage(&self, id: u64, before: u64, after: u64) {
        self.non_lineage.record(id, before, after);
    }

    pub fn record_non_cost_lineage(&self, id: u64, before: u64, after: u64) {
        self.non_lineage.record(id, before, after);
        self.non_cost_lineage.record(id, before, after);
    }

    pub fn structural_version(&self, id: u64, ver: u64) -> (u64, u64) {
        self.cost_only.effective(id, ver)
    }

    pub fn lineage_version(&self, id: u64, ver: u64) -> (u64, u64) {
        self.non_lineage.effective(id, ver)
    }

    pub fn cost_version(&self, id: u64, ver: u64) -> (u64, u64) {
        self.non_cost_lineage.effective(id, ver)
    }

    /// Combined narrow lineage and cost epochs for [`Catalog`].
    pub fn catalog_epochs(&self, id: u64, ver: u64) -> CatalogEpochs {
        CatalogEpochs { lineage: self.lineage_version(id, ver), cost: self.cost_version(id, ver) }
    }
}

/// Index of the first row matching `id` in `sessions`, via `catalog` once
/// `sessions.len() >= THRESHOLD` and `(id, version) != (0, 0)` (which matches `Catalog`'s
/// uninitialized default snapshot key), falling back to a linear untracked scan otherwise.
pub fn find_session_index(
    sessions: &Tracked<Vec<SessionInfo>>,
    catalog: Option<&Catalog>,
    bumps: &SharedCostBumps,
    id: &str,
) -> Option<usize> {
    let raw = Tracked::untracked(sessions);
    let cell_id = Tracked::id(sessions);
    let ver = Tracked::version(sessions);
    if raw.len() >= THRESHOLD
        && (cell_id, ver) != (0, 0)
        && let Some(catalog) = catalog
    {
        return catalog.lookup_index_untracked(sessions, id, bumps.catalog_epochs(cell_id, ver));
    }
    raw.iter().position(|x| x.id == id)
}

/// Sums `id`'s cost in USD by linear scan (its family's cost when `id` is a root), walking the
/// list a level at a time instead of walking each session up its parents.
pub fn family_cost_linear(sessions: &[SessionInfo], id: &str) -> f64 {
    let Some(info) = sessions.iter().find(|s| s.id == id) else {
        return 0.0;
    };
    if info.parent.is_some() {
        return info.cost;
    }
    let mut total = info.cost;
    // `level`, `next` and `wide` are reused across levels (`clear` keeps capacity) so a deep
    // family walk allocates each buffer once instead of once per level.
    let mut level: Vec<&str> = vec![id];
    let mut next: Vec<&SessionInfo> = Vec::new();
    let mut wide: HashSet<&str> = HashSet::new();
    // A parent cycle can't reach a root, which has no parent; the bound is for depth alone.
    for _ in 0..32 {
        wide.clear();
        if level.len() > 8 {
            wide.extend(level.iter().copied());
        }
        let member = |p: &str| if wide.is_empty() { level.contains(&p) } else { wide.contains(p) };
        next.clear();
        next.extend(sessions.iter().filter(|s| s.parent.as_deref().is_some_and(member)));
        if next.is_empty() {
            break;
        }
        total += next.iter().map(|s| s.cost).sum::<f64>();
        level.clear();
        level.extend(next.iter().map(|s| s.id.as_str()));
    }
    total
}

/// Merges listed child subagent sessions into `sessions` and `recent_page`. Returns `true` only
/// when `recent_page` or `sessions` changed; leaves `sessions` untouched (zero `Tracked` bumps,
/// zero [`Catalog`] rebuilds) when every child matches its existing row on all fields.
pub fn apply_children_listed(
    sessions: &mut Tracked<Vec<SessionInfo>>,
    recent_page: &mut Tracked<Page>,
    catalog: Option<&Catalog>,
    bumps: &SharedCostBumps,
    incoming: Vec<SessionInfo>,
) -> bool {
    if incoming.is_empty() {
        return false;
    }
    let mut changed = false;
    let mut iter = incoming.into_iter();
    // Fast path: stay read-only on `sessions` while every child matches so `Catalog` stays warm
    // with zero heap allocations and zero `DerefMut` bumps.
    let (mut first_info, first_idx) = loop {
        let Some(mut info) = iter.next() else {
            return changed;
        };
        if Tracked::untracked(recent_page).would_record_info(&info) {
            recent_page.record_info(&info);
            changed = true;
        }
        match find_session_index(sessions, catalog, bumps, &info.id) {
            Some(idx) => {
                let old = &Tracked::untracked(sessions)[idx];
                info.viewed = info.viewed.max(old.viewed);
                if !session_info_eq(old, &info) {
                    break (info, Some(idx));
                }
            }
            None => break (info, None),
        }
    };
    // Slow path: pre-resolve remaining IDs against the still-unmutated `sessions` / `Catalog` so
    // writing below bumps `Tracked::version` once and never rebuilds `Catalog` mid-loop. Only
    // in-place updates and appends occur below, so existing indices stay valid.
    let rest: Vec<(SessionInfo, Option<usize>)> = iter
        .map(|info| {
            let idx = find_session_index(sessions, catalog, bumps, &info.id);
            (info, idx)
        })
        .collect();
    let cell_id = Tracked::id(sessions);
    let before = Tracked::version(sessions);
    let before_lineage = bumps.lineage_version(cell_id, before);
    let old_len = Tracked::untracked(sessions).len();
    let missing =
        usize::from(first_idx.is_none()) + rest.iter().filter(|(_, idx)| idx.is_none()).count();
    let mut lineage_changed = first_idx.is_none();
    let mut parent_changed = false;
    let mut cost_changed = first_idx.is_none();
    let mut pushed: HashMap<SharedStr, usize> = HashMap::new();
    let track_pushed = !rest.is_empty();
    let rows = &mut **sessions;
    reserve_sessions_for_push(rows, missing);
    match first_idx {
        Some(idx) => {
            let old = &rows[idx];
            let reparented = old.parent != first_info.parent;
            parent_changed |= reparented;
            lineage_changed |= reparented
                || old.directory != first_info.directory
                || old.project != first_info.project;
            cost_changed |= old.cost.to_bits() != first_info.cost.to_bits();
            first_info.id = old.id.clone();
            rows[idx] = first_info;
        }
        None => {
            if track_pushed {
                pushed.insert(first_info.id.clone(), rows.len());
            }
            rows.push(first_info);
        }
    }
    for (mut info, existing) in rest {
        if Tracked::untracked(recent_page).would_record_info(&info) {
            recent_page.record_info(&info);
        }
        match existing.or_else(|| pushed.get(info.id.as_str()).copied()) {
            Some(idx) => {
                let old = &rows[idx];
                info.viewed = info.viewed.max(old.viewed);
                if !session_info_eq(old, &info) {
                    let reparented = old.parent != info.parent;
                    parent_changed |= reparented && idx < old_len;
                    lineage_changed |= reparented
                        || old.directory != info.directory
                        || old.project != info.project;
                    cost_changed |= old.cost.to_bits() != info.cost.to_bits();
                    info.id = old.id.clone();
                    rows[idx] = info;
                }
            }
            None => {
                lineage_changed = true;
                cost_changed = true;
                pushed.insert(info.id.clone(), rows.len());
                rows.push(info);
            }
        }
    }
    shrink_sessions_vec(rows, false);
    let new_len = rows.len();
    let after = Tracked::version(sessions);
    if !lineage_changed {
        if !cost_changed {
            bumps.record_non_cost_lineage(cell_id, before, after);
        } else {
            bumps.record_non_lineage(cell_id, before, after);
        }
    } else if !parent_changed
        && new_len > old_len
        && let Some(catalog) = catalog
    {
        catalog.note_push(
            sessions,
            RowPush {
                start_idx: old_len,
                before_ver: before,
                before_lineage_epoch: before_lineage,
                after_epochs: bumps.catalog_epochs(cell_id, after),
            },
        );
    }
    true
}

/// Applies a `session.usage.updated` cost delta in place, recording a cost-only bump and notifying
/// `catalog` when present. Returns `true` if `sid`'s cost bits changed.
pub fn apply_usage_updated(
    sessions: &mut Tracked<Vec<SessionInfo>>,
    catalog: Option<&Catalog>,
    bumps: &SharedCostBumps,
    sid: &str,
    cost: Option<f64>,
) -> bool {
    let Some(cost) = cost else { return false };
    let Some(idx) = find_session_index(sessions, catalog, bumps, sid) else { return false };
    let old_cost = Tracked::untracked(sessions)[idx].cost;
    if old_cost.to_bits() == cost.to_bits() {
        return false;
    }
    let id = Tracked::id(sessions);
    let before = Tracked::version(sessions);
    let before_cost_epoch = bumps.cost_version(id, before);
    sessions[idx].cost = cost;
    let after = Tracked::version(sessions);
    bumps.record_cost_only(id, before, after);
    if let Some(catalog) = catalog {
        let after_epochs = bumps.catalog_epochs(id, after);
        catalog.note_cost_delta(
            sessions,
            CostDelta {
                idx,
                old_cost,
                new_cost: cost,
                before_ver: before,
                before_cost_epoch,
                after_epochs,
            },
        );
    }
    true
}

/// Exhaustive field-for-field equality for [`SessionInfo`], using bit equality on `cost` so
/// `NaN` does not trigger repeated writes and `-0.0` vs `+0.0` stays faithful. Exhaustive
/// destructuring guarantees any newly added field must be compared here to compile.
pub fn session_info_eq(a: &SessionInfo, b: &SessionInfo) -> bool {
    let SessionInfo {
        id,
        parent,
        project,
        title,
        directory,
        updated,
        model,
        cost,
        idle,
        viewed,
        busy,
        agent,
        created,
        outcome,
        cold,
        browser,
        mute,
        marked_unread,
    } = a;
    // The marks aren't read from here once they have landed (`session::meta::marks`).
    let _ = (outcome, cold, mute, marked_unread);
    *id == b.id
        && *parent == b.parent
        && *project == b.project
        && *title == b.title
        && *directory == b.directory
        && *updated == b.updated
        && *model == b.model
        && cost.to_bits() == b.cost.to_bits()
        && *idle == b.idle
        && *viewed == b.viewed
        && *busy == b.busy
        && *agent == b.agent
        && *created == b.created
        && a.outcome_str() == b.outcome_str()
        && a.revert() == b.revert()
        && a.fork_source() == b.fork_source()
        && a.archived() == b.archived()
        && *browser == b.browser
}
