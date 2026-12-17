//! What a session cost, as Desktop's data store sums it (`session.cost` in
//! `client/src/solid/data.ts`): a subagent's session its own server total, a root its own plus
//! every session of its family the app holds. Opening a session lists all its direct subagents
//! (`session.sync(id, { children: true })`), and `session.usage.updated` keeps each total current
//! while a step or a subagent runs (`session::events`).

use std::collections::VecDeque;

use opencode_kit::client::Request;
use opencode_kit::model::{SessionInfo, SharedStr};
use rustc_hash::{FxHashMap, FxHashSet};

use crate::{App, Source};

/// Bounded per-cell capacity for UI-thread-shared bump counters across active windows and servers.
const MAX_TRACKED_CELLS: usize = 128;

/// Per-`Tracked::id(&sessions)` counter of ignored mutation deltas so narrow epochs advance
/// only on relevant writes and conservatively advance on any un-instrumented write.
struct BumpCounter(std::cell::RefCell<VecDeque<(u64, u64, u64)>>);

impl BumpCounter {
    const fn new() -> Self {
        Self(std::cell::RefCell::new(VecDeque::new()))
    }

    fn record(&self, id: u64, before: u64, after: u64) {
        let delta = after.wrapping_sub(before);
        if delta == 0 {
            return;
        }
        let mut entries = self.0.borrow_mut();
        if let Some(pos) = entries.iter().position(|(cid, _, _)| *cid == id) {
            let (_, last_ver, bumps) = &mut entries[pos];
            if before < *last_ver {
                entries.swap_remove_back(pos);
            } else {
                *last_ver = after;
                *bumps = bumps.wrapping_add(delta);
            }
        } else {
            if entries.len() >= MAX_TRACKED_CELLS {
                entries.pop_front();
            }
            entries.push_back((id, after, delta));
        }
    }

    fn effective(&self, id: u64, ver: u64) -> (u64, u64) {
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
        self.0.borrow_mut().swap_remove_back(stale_pos);
        (id, ver)
    }
}

/// UI-thread-shared per-`Tracked::id(&sessions)` accumulators of narrow mutation kinds so consumers
/// that ignore `.cost` (`sessions_structural_version`), ignore non-lineage metadata
/// (`sessions_lineage_version`), or care only about lineage + `.cost` (`sessions_cost_version`)
/// stay warm during streaming across all sibling windows and parked server halves.
struct SharedCostBumps {
    cost_only: BumpCounter,
    non_lineage: BumpCounter,
    non_cost_lineage: BumpCounter,
}

impl SharedCostBumps {
    const fn new() -> Self {
        Self {
            cost_only: BumpCounter::new(),
            non_lineage: BumpCounter::new(),
            non_cost_lineage: BumpCounter::new(),
        }
    }

    fn record_cost_only(&self, id: u64, before: u64, after: u64) {
        self.cost_only.record(id, before, after);
        self.non_lineage.record(id, before, after);
    }

    fn record_non_lineage(&self, id: u64, before: u64, after: u64) {
        self.non_lineage.record(id, before, after);
    }

    fn record_non_cost_lineage(&self, id: u64, before: u64, after: u64) {
        self.non_lineage.record(id, before, after);
        self.non_cost_lineage.record(id, before, after);
    }

    fn structural_version(&self, id: u64, ver: u64) -> (u64, u64) {
        self.cost_only.effective(id, ver)
    }

    fn lineage_version(&self, id: u64, ver: u64) -> (u64, u64) {
        self.non_lineage.effective(id, ver)
    }

    fn cost_version(&self, id: u64, ver: u64) -> (u64, u64) {
        self.non_cost_lineage.effective(id, ver)
    }
}

thread_local! {
    /// Shared across every `App` window and parked server half on the UI thread, keyed by globally
    /// monotonic `Tracked::id(&sessions)` so cross-window `.cost` and metadata-only updates never
    /// thrash sibling windows' structural or lineage stamps.
    static SHARED_COST_BUMPS: SharedCostBumps = const { SharedCostBumps::new() };
}

/// Zero-sized slot token retained for `PanelsFeature::register`; the live accumulators are
/// process/UI-thread-shared in [`SHARED_COST_BUMPS`].
#[derive(Default)]
pub(crate) struct CostOnlyBumps;

pub(crate) static COST_BUMPS: opencode_kernel::Slot<CostOnlyBumps> = opencode_kernel::Slot::new();

/// Non-cost structural version of a `sessions` cell given its `(Tracked::id, Tracked::version)`:
/// advances on every non-cost mutation (and on any server checkout swap via `Tracked::id`), while
/// staying constant across pure `.cost` updates in [`App::usage_updated`] across all windows on
/// the UI thread. Consumers that read `SessionInfo.cost` must use raw `Tracked::version`.
#[inline]
pub(crate) fn sessions_structural_version_cell(id: u64, ver: u64) -> (u64, u64) {
    SHARED_COST_BUMPS.with(|bumps| bumps.structural_version(id, ver))
}

#[inline]
pub(crate) fn sessions_structural_version_for(_app: &App, id: u64, ver: u64) -> (u64, u64) {
    sessions_structural_version_cell(id, ver)
}

#[inline]
pub(crate) fn sessions_structural_version(app: &App) -> (u64, u64) {
    sessions_structural_version_cell(rune::Tracked::id(&app.sessions), rune::Tracked::version(&app.sessions))
}

#[inline]
pub(crate) fn sessions_lineage_version_for(_app: &App, id: u64, ver: u64) -> (u64, u64) {
    SHARED_COST_BUMPS.with(|bumps| bumps.lineage_version(id, ver))
}

/// Parent/directory/project/row-layout lineage version of `app.sessions`: advances on inserts, removals,
/// reparenting, `directory` or `project` changes, server checkout swaps, or any un-instrumented write, while
/// staying constant across pure metadata and `.cost` in-place writes.
#[inline]
pub(crate) fn sessions_lineage_version(app: &App) -> (u64, u64) {
    sessions_lineage_version_for(app, rune::Tracked::id(&app.sessions), rune::Tracked::version(&app.sessions))
}

/// Lineage + `.cost` version of `app.sessions`: advances whenever lineage or any session's `.cost`
/// changes (or on any un-instrumented write), while staying constant across metadata-only writes.
#[inline]
pub(crate) fn sessions_cost_version(app: &App) -> (u64, u64) {
    let id = rune::Tracked::id(&app.sessions);
    let ver = rune::Tracked::version(&app.sessions);
    SHARED_COST_BUMPS.with(|bumps| bumps.cost_version(id, ver))
}

/// Combined narrow lineage and cost epochs for [`crate::session_catalog::Catalog`].
#[inline]
pub(crate) fn sessions_catalog_epochs(app: &App) -> crate::session_catalog::CatalogEpochs {
    let id = rune::Tracked::id(&app.sessions);
    let ver = rune::Tracked::version(&app.sessions);
    SHARED_COST_BUMPS.with(|bumps| crate::session_catalog::CatalogEpochs {
        lineage: bumps.lineage_version(id, ver),
        cost: bumps.cost_version(id, ver),
    })
}

/// Records an in-place `app.sessions` write that preserved row layout, `id`, `parent`, and
/// `directory` (while possibly modifying `.cost` and other metadata).
#[inline]
pub(crate) fn record_non_lineage_bump(_app: &App, id: u64, before: u64, after: u64) {
    SHARED_COST_BUMPS.with(|bumps| bumps.record_non_lineage(id, before, after));
}

/// Records an in-place `app.sessions` write that modified only metadata fields (neither row layout,
/// `id`, `parent`, `directory`, nor `.cost`).
#[inline]
pub(crate) fn record_non_cost_lineage_bump(_app: &App, id: u64, before: u64, after: u64) {
    SHARED_COST_BUMPS.with(|bumps| bumps.record_non_cost_lineage(id, before, after));
}

impl App {
    /// Updates `self.sessions[idx]` in place for a metadata-only field (neither `id`, `parent`,
    /// `directory`, `project`, nor `.cost`), keeping lineage and cost epochs stable.
    pub(crate) fn write_session_meta_at(&mut self, idx: usize, f: impl FnOnce(&mut SessionInfo)) {
        let id = rune::Tracked::id(&self.sessions);
        let before = rune::Tracked::version(&self.sessions);
        f(&mut self.sessions[idx]);
        let after = rune::Tracked::version(&self.sessions);
        record_non_cost_lineage_bump(self, id, before, after);
    }

    /// Session `id`'s cost in USD, its family's when it's a root. The family is every session
    /// whose parents the app holds up to `id` (`resolveRoot`); read once per frame for every
    /// session, so it walks the list a level at a time instead of each session up its parents.
    pub fn session_cost(&self, id: &str) -> f64 {
        let _ = &*self.sessions;
        self.session_cost_untracked(id)
    }

    /// Like [`App::session_cost`], reading `self.sessions` untracked so callers keyed on a narrow
    /// per-session cost stamp do not subscribe enclosing regions to unrelated session writes.
    pub fn session_cost_untracked(&self, id: &str) -> f64 {
        let sessions = rune::Tracked::untracked(&self.sessions);
        if sessions.len() >= crate::session_catalog::THRESHOLD {
            return self
                .kernel
                .slots
                .untracked(&crate::session_catalog::CATALOG)
                .lookup_untracked(&self.sessions, id, sessions_catalog_epochs(self))
                .map_or(0.0, |(_, cost)| cost);
        }
        let Some(info) = self.session_untracked(id) else { return 0.0 };
        if info.parent.is_some() {
            return info.cost;
        }
        let mut total = info.cost;
        // `level`, `next` and `wide` are reused across levels (`clear` keeps capacity) so a deep
        // family walk allocates each buffer once instead of once per level.
        let mut level: Vec<&str> = vec![id];
        let mut next: Vec<&SessionInfo> = Vec::new();
        let mut wide: FxHashSet<&str> = FxHashSet::default();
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

    /// Lists every direct subagent session of `id`, so its family's cost counts them.
    pub(crate) fn list_children(&self, id: &str) {
        if let Source::Live { requests: Some(r), .. } = &*self.source {
            r.send(Request::Children(id.to_owned())).ok();
        }
    }

    /// Index of the first row matching `id` in `self.sessions`, via the cached `CATALOG` index
    /// once `self.sessions.len() >= THRESHOLD` (keyed on `(Tracked::id, Tracked::version)`),
    /// falling back to a linear untracked scan below threshold, when the slot is absent, or if
    /// `(id, version) == (0, 0)` (which matches `Catalog`'s uninitialized default snapshot key).
    pub(crate) fn session_index(&self, id: &str) -> Option<usize> {
        let sessions = rune::Tracked::untracked(&self.sessions);
        if sessions.len() >= crate::session_catalog::THRESHOLD
            && (rune::Tracked::id(&self.sessions), rune::Tracked::version(&self.sessions)) != (0, 0)
            && let Some(catalog) = self.kernel.slots.try_untracked(&crate::session_catalog::CATALOG)
        {
            return catalog.lookup_index_untracked(&self.sessions, id, sessions_catalog_epochs(self));
        }
        sessions.iter().position(|x| x.id == id)
    }

    /// The answer to [`App::list_children`]: each subagent session joins the list, or updates
    /// the one it holds. Returns `true` only when `recent_page` or `self.sessions` changed;
    /// leaves `self.sessions` untouched (zero `Tracked` bumps, zero `CATALOG` rebuilds) when
    /// every child matches its existing row on all fields.
    pub(crate) fn children_listed(&mut self, sessions: Vec<SessionInfo>) -> bool {
        if sessions.is_empty() {
            return false;
        }
        let mut changed = false;
        let mut iter = sessions.into_iter();
        // Fast path: stay read-only on `self.sessions` while every child matches so `CATALOG`
        // stays warm with zero heap allocations and zero `DerefMut` bumps.
        let (mut first_info, first_idx) = loop {
            let Some(mut info) = iter.next() else {
                return changed;
            };
            if rune::Tracked::untracked(&self.recent_page).would_record_info(&info) {
                self.recent_page.record_info(&info);
                changed = true;
            }
            match self.session_index(&info.id) {
                Some(idx) => {
                    let old = &rune::Tracked::untracked(&self.sessions)[idx];
                    info.viewed = info.viewed.max(old.viewed);
                    if !session_info_eq(old, &info) {
                        break (info, Some(idx));
                    }
                }
                None => break (info, None),
            }
        };
        // Slow path: pre-resolve remaining IDs against the still-unmutated `self.sessions` /
        // `CATALOG` so writing below bumps `Tracked::version` once and never rebuilds `CATALOG`
        // mid-loop. Only in-place updates and appends occur below, so existing indices stay valid.
        let rest: Vec<(SessionInfo, Option<usize>)> = iter
            .map(|info| {
                let idx = self.session_index(&info.id);
                (info, idx)
            })
            .collect();
        let cell_id = rune::Tracked::id(&self.sessions);
        let before = rune::Tracked::version(&self.sessions);
        let missing = usize::from(first_idx.is_none())
            + rest.iter().filter(|(_, idx)| idx.is_none()).count();
        let mut lineage_changed = first_idx.is_none();
        let mut cost_changed = first_idx.is_none();
        let mut pushed: FxHashMap<SharedStr, usize> = FxHashMap::default();
        let track_pushed = !rest.is_empty();
        let rows = &mut *self.sessions;
        if missing > 0 && rows.capacity().saturating_sub(rows.len()) < missing {
            rows.reserve_exact(missing.saturating_add(crate::recent_page::SHRINK_HEADROOM));
        }
        match first_idx {
            Some(idx) => {
                let old = &rows[idx];
                lineage_changed |= old.parent != first_info.parent || old.directory != first_info.directory || old.project != first_info.project;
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
            if rune::Tracked::untracked(&self.recent_page).would_record_info(&info) {
                self.recent_page.record_info(&info);
            }
            match existing.or_else(|| pushed.get(info.id.as_str()).copied()) {
                Some(idx) => {
                    let old = &rows[idx];
                    info.viewed = info.viewed.max(old.viewed);
                    if !session_info_eq(old, &info) {
                        lineage_changed |= old.parent != info.parent || old.directory != info.directory || old.project != info.project;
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
        crate::recent_page::shrink_sessions_vec(rows, false);
        let after = rune::Tracked::version(&self.sessions);
        if !lineage_changed {
            if !cost_changed {
                record_non_cost_lineage_bump(self, cell_id, before, after);
            } else {
                record_non_lineage_bump(self, cell_id, before, after);
            }
        }
        true
    }

    /// `session.usage.updated`: a session's server total moved.
    pub(crate) fn usage_updated(&mut self, sid: &str, cost: Option<f64>) -> bool {
        let Some(cost) = cost else { return false };
        let Some(idx) = self.session_index(sid) else { return false };
        let old_cost = rune::Tracked::untracked(&self.sessions)[idx].cost;
        if old_cost.to_bits() == cost.to_bits() {
            return false;
        }
        let id = rune::Tracked::id(&self.sessions);
        let before = rune::Tracked::version(&self.sessions);
        let before_cost_epoch = sessions_cost_version(self);
        self.sessions[idx].cost = cost;
        let after = rune::Tracked::version(&self.sessions);
        SHARED_COST_BUMPS.with(|bumps| bumps.record_cost_only(id, before, after));
        if let Some(catalog) = self.kernel.slots.try_untracked(&crate::session_catalog::CATALOG) {
            let after_epochs = sessions_catalog_epochs(self);
            catalog.note_cost_delta(
                &self.sessions,
                crate::session_catalog::CostDelta {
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
}

/// Exhaustive field-for-field equality for [`SessionInfo`], using bit equality on `cost` so
/// `NaN` does not trigger repeated writes and `-0.0` vs `+0.0` stays faithful. Exhaustive
/// destructuring guarantees any newly added field must be compared here to compile.
pub(crate) fn session_info_eq(a: &SessionInfo, b: &SessionInfo) -> bool {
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
    } = a;
    let _ = (outcome, cold);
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
        && a.snoozed_until() == b.snoozed_until()
        && *browser == b.browser
}
