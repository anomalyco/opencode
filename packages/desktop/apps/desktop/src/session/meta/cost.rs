//! Desktop `COST_BUMPS` slot and `App` adapter over [`opencode_runtime::session_cost`].
//!
//! What a session cost, as Desktop's data store sums it (`session.cost` in
//! `client/src/solid/data.ts`): a subagent's session its own server total, a root its own plus
//! every session of its family the app holds. Opening a session lists all its direct subagents
//! (`session.sync(id, { children: true })`), and `session.usage.updated` keeps each total current
//! while a step or a subagent runs (`session::events`).

use opencode_kit::client::Request;
use opencode_kit::model::SessionInfo;
pub(crate) use opencode_runtime::session_cost::session_info_eq;
use opencode_runtime::session_cost::{
    BumpCounter, SharedCostBumps, apply_children_listed, apply_usage_updated, family_cost_linear,
    find_session_index,
};
use rune::Tracked;

use crate::{App, Source};

thread_local! {
    /// Shared across every `App` window and parked server half on the UI thread, keyed by globally
    /// monotonic `Tracked::id(&sessions)` so cross-window `.cost` and metadata-only updates never
    /// thrash sibling windows' structural or lineage stamps.
    static SHARED_COST_BUMPS: SharedCostBumps = const { SharedCostBumps::new() };
    /// Shared across every `App` window and parked server half on the UI thread, keyed by
    /// `Tracked::id(&projects)`, so pure `Project.active` timestamp bumps in `touch_project`
    /// keep structural project stamps warm while raw `Tracked::version` still wakes recency UIs.
    static SHARED_PROJECT_ACTIVE_BUMPS: BumpCounter = const { BumpCounter::new() };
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
    sessions_structural_version_cell(Tracked::id(&app.sessions), Tracked::version(&app.sessions))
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
    sessions_lineage_version_for(app, Tracked::id(&app.sessions), Tracked::version(&app.sessions))
}

/// Structural version of a `projects` cell given `(Tracked::id, Tracked::version)`: invariant
/// across pure `Project.active` writes while advancing on every other write or cell swap.
/// Consumers that sort or display `Project.active` (e.g. Home / ProjectSwitcher) must keep raw
/// `Tracked::version`.
#[inline]
pub(crate) fn projects_structural_version_cell(id: u64, ver: u64) -> (u64, u64) {
    SHARED_PROJECT_ACTIVE_BUMPS.with(|bumps| bumps.effective(id, ver))
}

#[inline]
pub(crate) fn projects_structural_version(app: &App) -> (u64, u64) {
    projects_structural_version_cell(Tracked::id(&app.projects), Tracked::version(&app.projects))
}

/// Records an in-place `app.projects` write that modified only `Project.active`.
#[inline]
pub(crate) fn record_project_active_only_bump(id: u64, before: u64, after: u64) {
    SHARED_PROJECT_ACTIVE_BUMPS.with(|bumps| bumps.record(id, before, after));
}

/// Lineage + `.cost` version of `app.sessions`: advances whenever lineage or any session's `.cost`
/// changes (or on any un-instrumented write), while staying constant across metadata-only writes.
#[inline]
pub(crate) fn sessions_cost_version(app: &App) -> (u64, u64) {
    let id = Tracked::id(&app.sessions);
    let ver = Tracked::version(&app.sessions);
    SHARED_COST_BUMPS.with(|bumps| bumps.cost_version(id, ver))
}

/// Combined narrow lineage and cost epochs for [`crate::session_catalog::Catalog`].
#[inline]
pub(crate) fn sessions_catalog_epochs(app: &App) -> crate::session_catalog::CatalogEpochs {
    let id = Tracked::id(&app.sessions);
    let ver = Tracked::version(&app.sessions);
    SHARED_COST_BUMPS.with(|bumps| bumps.catalog_epochs(id, ver))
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
    /// Appends `info` to `self.sessions` with bounded headroom and incrementally notifies a warm
    /// `CATALOG` snapshot so the next lookup or descendant walk avoids an O(N) rebuild.
    pub(crate) fn push_session(&mut self, info: SessionInfo) {
        let start_idx = Tracked::untracked(&self.sessions).len();
        let before = (start_idx >= crate::session_catalog::THRESHOLD)
            .then(|| (Tracked::version(&self.sessions), sessions_lineage_version(self)));
        let rows = &mut *self.sessions;
        opencode_runtime::recent_page::reserve_sessions_for_push(rows, 1);
        rows.push(info);
        if let Some((before_ver, before_lineage_epoch)) = before
            && let Some(catalog) = self.kernel.slots.try_untracked(&crate::session_catalog::CATALOG)
        {
            let after_epochs = sessions_catalog_epochs(self);
            catalog.note_push(
                &self.sessions,
                crate::session_catalog::RowPush {
                    start_idx,
                    before_ver,
                    before_lineage_epoch,
                    after_epochs,
                },
            );
        }
    }

    /// Updates `self.sessions[idx]` in place for a metadata-only field (neither `id`, `parent`,
    /// `directory`, `project`, nor `.cost`), keeping lineage and cost epochs stable.
    pub(crate) fn write_session_meta_at(&mut self, idx: usize, f: impl FnOnce(&mut SessionInfo)) {
        let id = Tracked::id(&self.sessions);
        let before = Tracked::version(&self.sessions);
        f(&mut self.sessions[idx]);
        let after = Tracked::version(&self.sessions);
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
        let sessions = Tracked::untracked(&self.sessions);
        if sessions.len() >= crate::session_catalog::THRESHOLD {
            return self
                .kernel
                .slots
                .untracked(&crate::session_catalog::CATALOG)
                .lookup_untracked(&self.sessions, id, sessions_catalog_epochs(self))
                .map_or(0.0, |(_, cost)| cost);
        }
        family_cost_linear(sessions, id)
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
        let raw = Tracked::untracked(&self.sessions);
        let catalog = if raw.len() >= crate::session_catalog::THRESHOLD
            && (Tracked::id(&self.sessions), Tracked::version(&self.sessions)) != (0, 0)
        {
            self.kernel.slots.try_untracked(&crate::session_catalog::CATALOG)
        } else {
            None
        };
        SHARED_COST_BUMPS.with(|bumps| find_session_index(&self.sessions, catalog, bumps, id))
    }

    /// The answer to [`App::list_children`]: each subagent session joins the list, or updates
    /// the one it holds. Returns `true` only when `recent_page` or `self.sessions` changed;
    /// leaves `self.sessions` untouched (zero `Tracked` bumps, zero `CATALOG` rebuilds) when
    /// every child matches its existing row on all fields.
    pub(crate) fn children_listed(&mut self, sessions: Vec<SessionInfo>) -> bool {
        if sessions.is_empty() {
            return false;
        }
        let catalog = {
            let raw = Tracked::untracked(&self.sessions);
            if raw.len() >= crate::session_catalog::THRESHOLD
                && (Tracked::id(&self.sessions), Tracked::version(&self.sessions)) != (0, 0)
            {
                self.kernel.slots.try_untracked(&crate::session_catalog::CATALOG)
            } else {
                None
            }
        };
        SHARED_COST_BUMPS.with(|bumps| {
            apply_children_listed(&mut self.sessions, &mut self.recent_page, catalog, bumps, sessions)
        })
    }

    /// `session.usage.updated`: a session's server total moved.
    pub(crate) fn usage_updated(&mut self, sid: &str, cost: Option<f64>) -> bool {
        if cost.is_none() {
            return false;
        }
        let catalog = if Tracked::untracked(&self.sessions).len()
            >= crate::session_catalog::THRESHOLD
        {
            self.kernel.slots.try_untracked(&crate::session_catalog::CATALOG)
        } else {
            None
        };
        SHARED_COST_BUMPS
            .with(|bumps| apply_usage_updated(&mut self.sessions, catalog, bumps, sid, cost))
    }
}
