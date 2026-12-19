//! Per-server recent-session index ([`Page`]), recency floor across prompt sends/receipts,
//! capacity shrinking, and export-time heap accounting.

use std::cell::Cell;
use std::collections::{HashSet, VecDeque};
use std::hash::Hash;

use opencode_kit::model::{SessionInfo, SharedStr};
use rustc_hash::{FxHashMap, FxHashSet};

use super::SHRINK_HEADROOM;

/// Per-server clean-check stamp for `prune_sessions_on_reclaim`: skips O(N) family-graph builds
/// when `sessions_structural_version`, `tabs_version`, and the kept-set inputs are unchanged.
#[derive(Clone, Copy, PartialEq, Eq)]
pub struct CleanReclaimStamp {
    pub sessions_structural: (u64, u64),
    pub tabs_version: (u64, u64),
    pub kept_set_digest: u64,
}

#[derive(Clone, Default)]
pub struct Page {
    /// Indexed `(active_ms, idle_ms)` per session from the latest listed page, keyed by
    /// inline-SSO [`SharedStr`] (`0 B` heap for `<= 30 B` session IDs).
    pub(super) entries: FxHashMap<SharedStr, (i64, i64)>,
    /// Range of the server page's sort key (`time.updated`, else `time.created`) among entries.
    /// Kept separate from `active_ms` because the server pages by `time.updated`.
    pub(super) range: Option<(i64, i64)>,
    pub(super) sends: FxHashMap<String, SendTime>,
    pub(super) receipts: VecDeque<(String, String)>,
    pub(super) clean_reclaim: Cell<Option<CleanReclaimStamp>>,
}

/// `createSessionRecency` (packages/app/src/runtime/server/data.ts:95-98,139-188).
/// After catch-up, keep the server's time as a floor for a stale page.
#[derive(Clone, Copy)]
pub(super) enum SendTime {
    Accepted { sent_at: i64, server_activity_at: i64 },
    CaughtUp(i64),
}

fn shrink_map<K: Eq + Hash, V>(map: &mut FxHashMap<K, V>) {
    let target = map.len().saturating_add(SHRINK_HEADROOM);
    if map.capacity() > target.saturating_add(32) {
        map.shrink_to(target);
    }
}

/// The session list is ordered by `time.updated` on the server, so page membership and bounds
/// follow that sort key while display activity (`active_ms`) follows `time.idle`.
pub(super) fn server_ms(session: &SessionInfo) -> i64 {
    if session.updated > 0 {
        session.updated
    } else {
        session.created
    }
}

impl Page {
    /// Approximate heap bytes owned by this page (deduplicating spilled `SharedStr` heap IDs).
    pub fn estimated_bytes(&self, seen_bytes: &mut HashSet<usize>) -> usize {
        let mut total = self
            .entries
            .capacity()
            .saturating_mul(size_of::<SharedStr>() + size_of::<(i64, i64)>() + 1)
            .saturating_add(
                self.sends
                    .capacity()
                    .saturating_mul(size_of::<String>() + size_of::<SendTime>() + 1),
            )
            .saturating_add(
                self.receipts
                    .capacity()
                    .saturating_mul(size_of::<(String, String)>()),
            );
        for k in self.entries.keys() {
            total = total.saturating_add(k.heap_bytes(seen_bytes));
        }
        for k in self.sends.keys() {
            total = total.saturating_add(k.capacity());
        }
        for (sid, pid) in &self.receipts {
            total = total.saturating_add(sid.capacity()).saturating_add(pid.capacity());
        }
        total
    }

    pub(super) fn listed(&mut self, list: &[SessionInfo]) {
        self.entries.clear();
        let target = list.len().saturating_add(SHRINK_HEADROOM);
        if self.entries.capacity() > target.saturating_add(32) {
            self.entries.shrink_to(target);
        }
        let mut min = i64::MAX;
        let mut max = i64::MIN;
        for session in list {
            self.observe(session);
            self.entries
                .insert(session.id.clone(), (session.active_ms(), session.idle.unwrap_or(0)));
            let key = server_ms(session);
            min = min.min(key);
            max = max.max(key);
        }
        self.range = (!list.is_empty()).then_some((min, max));
    }

    /// Whether `record_info(info)` would advance an indexed session's `idle` recency.
    pub fn would_record_info(&self, info: &SessionInfo) -> bool {
        let Some(&(_, indexed_idle)) = self.entries.get(info.id.as_str()) else {
            return false;
        };
        info.idle.unwrap_or(0) > indexed_idle
    }

    /// Ports `mergeRootSessionIndex` (`packages/app/src/runtime/server/session-index.ts:4-20`)
    /// without mutating `SessionInfo` in `app.sessions`: records a newer completed-run `idle`
    /// timestamp when `info.idle > indexed_idle`, keeping raw `info.updated` intact for transcript
    /// cache invalidation (`pages/mod.rs:519,589`) and plugin `Sessions:Get`.
    pub fn record_info(&mut self, info: &SessionInfo) {
        let Some(entry) = self.entries.get_mut(info.id.as_str()) else {
            return;
        };
        let next_idle = info.idle.unwrap_or(0);
        if next_idle > entry.1 {
            *entry = (info.active_ms(), next_idle);
        }
    }

    fn clamped_ms(&self, session: &SessionInfo) -> i64 {
        let Some(&(indexed_activity, indexed_idle)) = self.entries.get(session.id.as_str()) else {
            return session.active_ms();
        };
        if session.idle.unwrap_or(0) > indexed_idle {
            session.active_ms()
        } else {
            indexed_activity
        }
    }

    pub fn would_observe(&self, session: &SessionInfo) -> bool {
        matches!(
            self.sends.get(session.id.as_str()),
            Some(SendTime::Accepted { server_activity_at, .. })
                if session.active_ms() > *server_activity_at
        )
    }

    pub fn observe(&mut self, session: &SessionInfo) {
        if let Some(state) = self.sends.get_mut(session.id.as_str())
            && let SendTime::Accepted { server_activity_at, .. } = *state
            && session.active_ms() > server_activity_at
        {
            *state = SendTime::CaughtUp(session.active_ms());
        }
    }

    /// Records a sent prompt receipt and raises this session's recency floor to `sent_at`.
    /// Returns `false` when `prompt` was already recorded.
    pub fn accepted(&mut self, session: &str, prompt: &str, sent_at: i64, raw: i64) -> bool {
        // The enqueue and HTTP receipt can land in either order, even across a list reload.
        if self.receipts.iter().any(|(_, id)| id == prompt) {
            return false;
        }
        self.receipts.push_back((session.to_owned(), prompt.to_owned()));
        if self.receipts.len() > 512
            && let Some((old, _)) = self.receipts.pop_front()
            && !self.receipts.iter().any(|(session, _)| session == &old)
        {
            self.sends.remove(&old);
        }
        let previous = match self.sends.get(session) {
            Some(SendTime::Accepted { server_activity_at, .. }) => *server_activity_at,
            Some(SendTime::CaughtUp(time)) => *time,
            None => 0,
        };
        let server_activity_at = raw
            .max(previous)
            .max(self.entries.get(session).map_or(0, |&(t, _)| t));
        self.sends.insert(
            session.to_owned(),
            SendTime::Accepted { sent_at, server_activity_at },
        );
        true
    }

    fn project(&self, id: &str, raw: i64) -> i64 {
        match self.sends.get(id) {
            Some(SendTime::Accepted { sent_at, .. }) => raw.max(*sent_at),
            Some(SendTime::CaughtUp(time)) => raw.max(*time),
            None => raw,
        }
    }

    pub fn active_ms(&self, session: &SessionInfo) -> i64 {
        self.project(session.id.as_str(), self.clamped_ms(session))
    }

    pub fn time(&self, session: &SessionInfo) -> i64 {
        // A known session past the page stays behind its oldest row. A new one may join it.
        let snapshot = match (self.entries.get(session.id.as_str()), self.range) {
            (Some(&(indexed_activity, indexed_idle)), _) => {
                if session.idle.unwrap_or(0) > indexed_idle {
                    session.active_ms()
                } else {
                    indexed_activity
                }
            }
            (None, Some((oldest, newest))) if session.created <= newest => {
                session.active_ms().min(oldest)
            }
            _ => session.active_ms(),
        };
        self.project(session.id.as_str(), snapshot)
    }

    /// Returns the last clean-reclaim stamp stored on this page without bumping tracked cells.
    pub fn clean_reclaim(&self) -> Option<CleanReclaimStamp> {
        self.clean_reclaim.get()
    }

    /// Updates the clean-reclaim stamp stored on this page without bumping tracked cells.
    pub fn set_clean_reclaim(&self, stamp: Option<CleanReclaimStamp>) {
        self.clean_reclaim.set(stamp);
    }

    pub(super) fn has_sends_or_receipts(&self) -> bool {
        !self.sends.is_empty() || !self.receipts.is_empty()
    }

    #[inline]
    fn can_prune_evicted_send(&self, sid: &str, evicted: &FxHashSet<SharedStr>) -> bool {
        evicted.contains(sid) && !matches!(self.sends.get(sid), Some(SendTime::Accepted { .. }))
    }

    pub(super) fn has_evicted_sends(&self, evicted: &FxHashSet<SharedStr>) -> (bool, bool) {
        if evicted.is_empty() {
            return (false, false);
        }
        (
            self.sends.keys().any(|id| self.can_prune_evicted_send(id, evicted)),
            self.receipts.iter().any(|(sid, _)| self.can_prune_evicted_send(sid, evicted)),
        )
    }

    pub(super) fn prune_dead_entries(&mut self, live: &FxHashSet<SharedStr>) {
        self.entries.retain(|id, _| live.contains(id));
        shrink_map(&mut self.entries);
    }

    /// Drops settled `sends` and `receipts` only for explicitly evicted sessions (never touching
    /// newly sent sessions not yet in `ServerData::sessions` or unresolved `SendTime::Accepted`
    /// entries).
    pub(super) fn prune_evicted_sends(
        &mut self,
        evicted: &FxHashSet<SharedStr>,
        prune_sends: bool,
        prune_receipts: bool,
    ) {
        if prune_receipts {
            let sends = &self.sends;
            self.receipts.retain(|(sid, _)| {
                !(evicted.contains(sid.as_str())
                    && !matches!(sends.get(sid.as_str()), Some(SendTime::Accepted { .. })))
            });
            let target = self.receipts.len().saturating_add(SHRINK_HEADROOM);
            if self.receipts.capacity() > target.saturating_add(32) {
                self.receipts.shrink_to(target);
            }
        }
        if prune_sends {
            self.sends.retain(|id, state| {
                !(evicted.contains(id.as_str()) && !matches!(state, SendTime::Accepted { .. }))
            });
            shrink_map(&mut self.sends);
        }
    }
}
