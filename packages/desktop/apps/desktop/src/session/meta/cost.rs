//! What a session cost, as Desktop's data store sums it (`session.cost` in
//! `client/src/solid/data.ts`): a subagent's session its own server total, a root its own plus
//! every session of its family the app holds. Opening a session lists all its direct subagents
//! (`session.sync(id, { children: true })`), and `session.usage.updated` keeps each total current
//! while a step or a subagent runs (`session::events`).

use std::collections::{HashMap, HashSet};

use opencode_kit::client::Request;
use opencode_kit::model::SessionInfo;

use crate::{App, Source};

/// Per-`Tracked::id(&app.sessions)` accumulator of pure `SessionInfo.cost` writes from
/// [`App::usage_updated`], so stamps that ignore `.cost` stay stable during streaming.
#[derive(Default)]
pub(crate) struct CostOnlyBumps(std::cell::RefCell<Vec<(u64, u64, u64)>>);

impl CostOnlyBumps {
    pub(crate) fn record(&self, id: u64, before: u64, after: u64) {
        let delta = after.wrapping_sub(before);
        if delta == 0 {
            return;
        }
        let mut entries = self.0.borrow_mut();
        if let Some((_, last_ver, bumps)) = entries.iter_mut().find(|(cid, _, _)| *cid == id) {
            if before < *last_ver {
                *last_ver = after;
                *bumps = delta;
            } else {
                *last_ver = after;
                *bumps = bumps.wrapping_add(delta);
            }
        } else {
            if entries.len() >= 64 {
                entries.remove(0);
            }
            entries.push((id, after, delta));
        }
    }

    fn structural_version(&self, id: u64, ver: u64) -> (u64, u64) {
        let mut entries = self.0.borrow_mut();
        if let Some(pos) = entries.iter().position(|(cid, _, _)| *cid == id) {
            let (_, last_ver, bumps) = entries[pos];
            if ver < last_ver {
                entries.swap_remove(pos);
                return (id, ver);
            }
            return (id, ver.wrapping_sub(bumps));
        }
        (id, ver)
    }
}

pub(crate) static COST_BUMPS: opencode_kernel::Slot<CostOnlyBumps> = opencode_kernel::Slot::new();

/// Non-cost structural version of `app.sessions`: advances on every non-cost mutation (and on any
/// server checkout swap via `Tracked::id`), while staying constant across pure `.cost` updates in
/// [`App::usage_updated`]. Consumers that read `SessionInfo.cost` must use raw `Tracked::version`.
#[inline]
pub(crate) fn sessions_structural_version(app: &App) -> (u64, u64) {
    let id = rune::Tracked::id(&app.sessions);
    let ver = rune::Tracked::version(&app.sessions);
    match app.kernel.slots.try_untracked(&COST_BUMPS) {
        Some(bumps) => bumps.structural_version(id, ver),
        None => (id, ver),
    }
}

impl App {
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
                .lookup_untracked(&self.sessions, id)
                .map_or(0.0, |(_, cost)| cost);
        }
        let Some(info) = self.session_untracked(id) else { return 0.0 };
        if info.parent.is_some() {
            return info.cost;
        }
        let mut total = info.cost;
        let mut level = vec![id];
        // A parent cycle can't reach a root, which has no parent; the bound is for depth alone.
        for _ in 0..32 {
            let wide: HashSet<&str> = if level.len() > 8 { level.iter().copied().collect() } else { HashSet::new() };
            let member = |p: &str| if wide.is_empty() { level.contains(&p) } else { wide.contains(p) };
            let next: Vec<&SessionInfo> = sessions.iter().filter(|s| s.parent.as_deref().is_some_and(member)).collect();
            if next.is_empty() {
                break;
            }
            total += next.iter().map(|s| s.cost).sum::<f64>();
            level = next.iter().map(|s| s.id.as_str()).collect();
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
            return catalog.lookup_index_untracked(&self.sessions, id);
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
        let mut pushed: HashMap<String, usize> = HashMap::new();
        let track_pushed = !rest.is_empty();
        let rows = &mut *self.sessions;
        match first_idx {
            Some(idx) => {
                first_info.id = rows[idx].id.clone();
                rows[idx] = first_info;
            }
            None => {
                if track_pushed {
                    pushed.insert(first_info.id.to_string(), rows.len());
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
                        info.id = old.id.clone();
                        rows[idx] = info;
                    }
                }
                None => {
                    pushed.insert(info.id.to_string(), rows.len());
                    rows.push(info);
                }
            }
        }
        true
    }

    /// `session.usage.updated`: a session's server total moved.
    pub(crate) fn usage_updated(&mut self, sid: &str, cost: Option<f64>) -> bool {
        let Some(cost) = cost else { return false };
        let Some(idx) = self.session_index(sid) else { return false };
        if rune::Tracked::untracked(&self.sessions)[idx].cost.to_bits() == cost.to_bits() {
            return false;
        }
        let id = rune::Tracked::id(&self.sessions);
        let before = rune::Tracked::version(&self.sessions);
        self.sessions[idx].cost = cost;
        let after = rune::Tracked::version(&self.sessions);
        if let Some(bumps) = self.kernel.slots.try_untracked(&COST_BUMPS) {
            bumps.record(id, before, after);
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
        archived,
        metadata,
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
        && *archived == b.archived
        && *metadata == b.metadata
        && *browser == b.browser
}
