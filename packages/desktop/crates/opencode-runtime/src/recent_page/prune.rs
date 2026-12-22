//! Session-list retention policies, ancestor-chain lookup, and `Vec<SessionInfo>` capacity
//! shrinking shared by `App::sessions_listed`, active/maintenance memory sweeps, and
//! `memory_reclaim/keep.rs`.

use std::collections::{HashMap, HashSet};
use std::hash::BuildHasher;

use opencode_kit::model::SessionInfo;
use rustc_hash::FxHashSet;

/// High-water retention ceiling for total `ServerData::sessions` rows after merging a fresh
/// newest-500 page. Protected rows and the separate [`MAX_RETAINED_ROOTS`] active-root budget are
/// always kept even when their combined count exceeds this ceiling.
#[cfg(not(target_arch = "wasm32"))]
const MAX_RETAINED_SESSIONS: usize = 1_000;
/// Matches the newest-500 page fetch size so fresh refreshes avoid fruitless pruning passes while
/// still capping historical accumulation at half the desktop ceiling on `wasm32`.
#[cfg(target_arch = "wasm32")]
const MAX_RETAINED_SESSIONS: usize = 500;

/// Independent retention budget for unarchived root sessions (`parent.is_none() && archived.is_none()`)
/// so large protected subagent trees on open tabs cannot starve older active roots out of memory.
#[cfg(not(target_arch = "wasm32"))]
const MAX_RETAINED_ROOTS: usize = 1_000;
#[cfg(target_arch = "wasm32")]
const MAX_RETAINED_ROOTS: usize = 500;

/// Retention cap for 0-tab parked servers (no open tabs, shown route, or sibling-window views),
/// preserving any explicitly pinned, running, pending, or archived-peek sessions.
pub(super) const PARKED_NO_TAB_MAX_ROOTS: usize = 250;
const PARKED_NO_TAB_MAX_SESSIONS: usize = 250;

/// Ceiling on unread root session pinning outside `SESSION_INDEX_LIMIT` so large historical unread
/// backlogs cannot pin unbounded rows in `ServerData::sessions`.
pub(super) const MAX_UNREAD_ROOT_PINS: usize = opencode_kit::client::SESSION_INDEX_LIMIT;

#[derive(Clone, Copy)]
pub struct PrunePolicy {
    pub(super) max_sessions: usize,
    pub(super) max_roots: usize,
    /// When `true` (`Maintenance` / `FullRest` / tab close / 0-tab parked server), drop
    /// unreferenced completed subagents even while total session count is at or below
    /// `max_sessions`, while preserving 100% of every open tab's, running session's, and
    /// resident transcript's subagent tree.
    pub(super) prune_orphan_subagents: bool,
}

impl PrunePolicy {
    pub const fn listed() -> Self {
        Self {
            max_sessions: MAX_RETAINED_SESSIONS,
            max_roots: MAX_RETAINED_ROOTS,
            prune_orphan_subagents: false,
        }
    }

    pub const fn for_reclaim(mode: ReclaimMode) -> Self {
        match mode {
            ReclaimMode::Active => Self::listed(),
            ReclaimMode::Maintenance => Self {
                max_sessions: MAX_RETAINED_SESSIONS,
                max_roots: MAX_RETAINED_ROOTS,
                prune_orphan_subagents: true,
            },
            ReclaimMode::ParkedZeroTab => Self {
                max_sessions: PARKED_NO_TAB_MAX_SESSIONS,
                max_roots: PARKED_NO_TAB_MAX_ROOTS,
                prune_orphan_subagents: true,
            },
        }
    }

    /// Returns `true` when `list` could have at least one row evicted under this policy.
    pub fn should_prune(self, list: &[SessionInfo]) -> bool {
        list.len() > self.max_sessions
            || (self.prune_orphan_subagents && list.iter().any(|s| s.parent.is_some()))
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Hash)]
pub enum ReclaimMode {
    /// 30 s `SweepMode::Active` on an active/tabbed server: trims `Vec<SessionInfo>` slack and
    /// caps rows above `MAX_RETAINED_SESSIONS` using `PrunePolicy::listed()` (never drops orphan
    /// subagents mid-interaction).
    Active,
    /// `Maintenance` / `FullRest` / tab close on an active server (prunes orphan subagents).
    Maintenance,
    /// 0-tab parked server during `sessions_listed`, 30 s `SweepMode::Active`, `Maintenance`,
    /// `FullRest`, or tab close (250-root cap + orphan-subagent prune).
    ParkedZeroTab,
}

/// Cycle-safe, arbitrary-depth ancestor membership test shared with `memory_reclaim/keep.rs`.
/// Returns `true` if `cur` or any transitive `parent_of` ancestor belongs to `seeds` (including an
/// unloaded seed parent ID whose own `SessionInfo` has not landed yet). Zero heap allocation for
/// chains of depth `<= 16`.
pub fn has_ancestor_in<'s, 'k, S: BuildHasher>(
    mut cur: &'s str,
    seeds: &HashSet<&'k str, S>,
    mut parent_of: impl FnMut(&str) -> Option<&'s str>,
) -> bool {
    const INLINE_CAP: usize = 16;
    let mut inline: [&str; INLINE_CAP] = [""; INLINE_CAP];
    let mut len = 0usize;
    while len < INLINE_CAP {
        if seeds.contains(cur) {
            return true;
        }
        if inline[..len].contains(&cur) {
            return false;
        }
        inline[len] = cur;
        len += 1;
        let Some(p) = parent_of(cur) else {
            return false;
        };
        cur = p;
    }
    let mut seen: FxHashSet<&str> =
        FxHashSet::with_capacity_and_hasher(INLINE_CAP * 2, Default::default());
    seen.extend(inline);
    loop {
        if seeds.contains(cur) {
            return true;
        }
        if !seen.insert(cur) {
            return false;
        }
        let Some(p) = parent_of(cur) else {
            return false;
        };
        cur = p;
    }
}

pub(super) fn mark_family<'a>(
    id: &'a str,
    id_to_idx: &HashMap<&str, usize>,
    protected: &mut [bool],
    seeds: &mut [bool],
    seed_ids: &mut HashSet<&'a str>,
) {
    seed_ids.insert(id);
    if let Some(&idx) = id_to_idx.get(id) {
        protected[idx] = true;
        seeds[idx] = true;
    }
}

/// Minimum `sessions` vector capacity retained before `shrink_to` reclaims peak list spikes.
#[cfg(not(target_arch = "wasm32"))]
const MIN_SHRINK_CAPACITY: usize = 256;
#[cfg(target_arch = "wasm32")]
const MIN_SHRINK_CAPACITY: usize = 128;

/// Minimum extra slots retained as headroom so subsequent live pushes do not immediately
/// reallocate (also reused by `page.rs` map/set shrinking).
pub const SHRINK_HEADROOM: usize = 16;

/// Upper bound on proportional `Vec<SessionInfo>` reserve and shrink headroom.
const MAX_SESSIONS_HEADROOM: usize = 1_024;

/// Minimum excess capacity above `floor` required before `shrink_to` reclaims memory.
const MIN_SHRINK_TRIGGER_SLACK: usize = 64;

/// Upper bound on proportional excess capacity above `floor` required before `shrink_to`.
const MAX_SHRINK_TRIGGER_SLACK: usize = 2_048;

/// Proportional bounded headroom for `Vec<SessionInfo>` (`len / 8`, clamped to `16..=1024`).
/// Always strictly below `sessions_shrink_slack(len)` (`2x`–`4x` hysteresis gap) so growth and
/// shrink cannot oscillate.
#[inline]
pub fn sessions_headroom(len: usize) -> usize {
    (len / 8).clamp(SHRINK_HEADROOM, MAX_SESSIONS_HEADROOM)
}

/// Proportional excess capacity above `floor` that triggers `shrink_to` (`len / 4`, clamped to
/// `64..=2048`).
#[inline]
fn sessions_shrink_slack(len: usize) -> usize {
    (len / 4).clamp(MIN_SHRINK_TRIGGER_SLACK, MAX_SHRINK_TRIGGER_SLACK)
}

/// Reserves capacity for `add` upcoming `SessionInfo` insertions plus proportional bounded
/// headroom whenever spare capacity is insufficient, avoiding both fixed `+16` reallocation
/// churn at large `len` and `Vec`'s full `2x` doubling spike.
#[inline]
pub fn reserve_sessions_for_push(sessions: &mut Vec<SessionInfo>, add: usize) {
    if add == 0 {
        return;
    }
    let len = sessions.len();
    if sessions.capacity().saturating_sub(len) < add {
        let target_len = len.saturating_add(add);
        sessions.reserve_exact(add.saturating_add(sessions_headroom(target_len)));
    }
}

#[inline]
fn sessions_shrink_floor(len: usize, parked_zero_tab: bool) -> usize {
    let min_cap = if parked_zero_tab {
        MIN_SHRINK_CAPACITY.min(PARKED_NO_TAB_MAX_SESSIONS)
    } else {
        MIN_SHRINK_CAPACITY
    };
    len.max(min_cap)
}

#[inline]
pub fn needs_sessions_shrink(len: usize, capacity: usize, parked_zero_tab: bool) -> bool {
    capacity
        > sessions_shrink_floor(len, parked_zero_tab).saturating_add(sessions_shrink_slack(len))
}

/// Reclaims excess `Vec<SessionInfo>` slack above `floor + sessions_shrink_slack(len)`,
/// leaving `sessions_headroom(len)` spare slots above `floor`. Returns `true` when shrunk.
pub fn shrink_sessions_vec(sessions: &mut Vec<SessionInfo>, parked_zero_tab: bool) -> bool {
    let len = sessions.len();
    let floor = sessions_shrink_floor(len, parked_zero_tab);
    if sessions.capacity() > floor.saturating_add(sessions_shrink_slack(len)) {
        sessions.shrink_to(floor.saturating_add(sessions_headroom(len)));
        true
    } else {
        false
    }
}

/// Marks the full transitive ancestor chain of every protected index in `protected`.
/// Stopping at an already-marked parent is cycle-safe and strictly `O(N)` because the outer loop
/// visits every initially-protected node and each newly-marked node is walked immediately.
pub(super) fn mark_ancestors(parent_idx: &[Option<usize>], protected: &mut [bool]) {
    for start in 0..parent_idx.len() {
        if !protected[start] {
            continue;
        }
        let mut cur = start;
        while let Some(p_idx) = parent_idx[cur] {
            if protected[p_idx] {
                break;
            }
            protected[p_idx] = true;
            cur = p_idx;
        }
    }
}
