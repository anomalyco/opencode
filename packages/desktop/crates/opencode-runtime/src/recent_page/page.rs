//! Per-server recent-session index ([`Page`]), recency floor across prompt sends/receipts,
//! capacity shrinking, and export-time heap accounting.

use std::cell::Cell;
use std::collections::{HashMap, HashSet, VecDeque};
use std::hash::{BuildHasher, Hash};

use opencode_kit::model::{SessionInfo, SharedStr};

use super::SHRINK_HEADROOM;

/// Minimum receipt count before allocating a boxed SipHash index for `Page::receipts`.
const RECEIPT_INDEX_THRESHOLD: usize = 8;

/// Bounded SipHash side index for `Page::receipts` (`<= 512` entries, allocated lazily above
/// [`RECEIPT_INDEX_THRESHOLD`] and dropped once receipts fall back to or below that threshold).
#[derive(Clone, Default)]
struct ReceiptIndex {
    prompts: HashSet<SharedStr>,
    sessions: HashMap<SharedStr, u16>,
}

impl ReceiptIndex {
    fn from_receipts(receipts: &VecDeque<(SharedStr, SharedStr)>) -> Self {
        let mut prompts = HashSet::with_capacity(receipts.len());
        let mut sessions = HashMap::with_capacity(receipts.len());
        for (sid, pid) in receipts {
            prompts.insert(pid.clone());
            *sessions.entry(sid.clone()).or_insert(0) += 1;
        }
        Self { prompts, sessions }
    }
}

fn decrement_session(sessions: &mut HashMap<SharedStr, u16>, sid: &str) -> bool {
    if let Some(count) = sessions.get_mut(sid)
        && *count > 1
    {
        *count -= 1;
        return false;
    }
    sessions.remove(sid);
    true
}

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
    pub(super) entries: HashMap<SharedStr, (i64, i64)>,
    /// Range of the server page's sort key (`time.updated`, else `time.created`) among entries.
    /// Kept separate from `active_ms` because the server pages by `time.updated`.
    pub(super) range: Option<(i64, i64)>,
    /// Whether the latest listed page contained fewer than `SESSION_INDEX_LIMIT` rows and has not
    /// since had entries pruned.
    complete: bool,
    pub(super) sends: HashMap<String, SendTime>,
    pub(super) receipts: VecDeque<(SharedStr, SharedStr)>,
    receipt_index: Option<Box<ReceiptIndex>>,
    pub(super) clean_reclaim: Cell<Option<CleanReclaimStamp>>,
}

/// `createSessionRecency` (packages/app/src/runtime/server/data.ts:95-98,139-188).
/// After catch-up, keep the server's time as a floor for a stale page.
#[derive(Clone, Copy)]
pub(super) enum SendTime {
    Accepted { sent_at: i64, server_activity_at: i64 },
    CaughtUp(i64),
}

fn shrink_map<K: Eq + Hash, V, S: BuildHasher>(map: &mut HashMap<K, V, S>) {
    let target = map.len().saturating_add(SHRINK_HEADROOM);
    if map.capacity() > target.saturating_add(32) {
        map.shrink_to(target);
    }
}

fn shrink_set<K: Eq + Hash, S: BuildHasher>(set: &mut HashSet<K, S>) {
    let target = set.len().saturating_add(SHRINK_HEADROOM);
    if set.capacity() > target.saturating_add(32) {
        set.shrink_to(target);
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
                    .saturating_mul(size_of::<(SharedStr, SharedStr)>()),
            );
        if let Some(idx) = &self.receipt_index {
            total = total
                .saturating_add(size_of::<ReceiptIndex>())
                .saturating_add(idx.prompts.capacity().saturating_mul(size_of::<SharedStr>() + 1))
                .saturating_add(
                    idx.sessions.capacity().saturating_mul(size_of::<(SharedStr, u16)>() + 1),
                );
            for sid in idx.sessions.keys() {
                total = total.saturating_add(sid.heap_bytes(seen_bytes));
            }
        }
        for k in self.entries.keys() {
            total = total.saturating_add(k.heap_bytes(seen_bytes));
        }
        for k in self.sends.keys() {
            total = total.saturating_add(k.capacity());
        }
        for (sid, pid) in &self.receipts {
            total = total
                .saturating_add(sid.heap_bytes(seen_bytes))
                .saturating_add(pid.heap_bytes(seen_bytes));
        }
        total
    }

    /// Whether the latest listed active-root page was complete (untruncated by the page limit and
    /// not subsequently pruned).
    pub fn is_complete(&self) -> bool {
        self.complete
    }

    pub(super) fn listed(&mut self, list: &[SessionInfo]) {
        self.complete = list.len() < opencode_kit::client::SESSION_INDEX_LIMIT;
        self.entries.clear();
        if list.is_empty() {
            shrink_map(&mut self.entries);
            self.range = None;
            return;
        }
        let target = list.len().saturating_add(SHRINK_HEADROOM);
        if self.entries.capacity() > target.saturating_add(32) {
            self.entries.shrink_to(target);
        } else {
            self.entries.reserve(list.len());
        }
        let mut min = i64::MAX;
        let mut max = i64::MIN;
        let has_sends = !self.sends.is_empty();
        for session in list {
            if has_sends {
                self.observe(session);
            }
            self.entries
                .insert(session.id.clone(), (session.active_ms(), session.idle.unwrap_or(0)));
            let key = server_ms(session);
            min = min.min(key);
            max = max.max(key);
        }
        self.range = Some((min, max));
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
        let dup = match &self.receipt_index {
            Some(idx) => idx.prompts.contains(prompt),
            None => self.receipts.iter().any(|(_, id)| id.as_str() == prompt),
        };
        if dup {
            return false;
        }
        if let Some(idx) = self.receipt_index.as_deref_mut() {
            let sid = SharedStr::new(session);
            let pid = SharedStr::new(prompt);
            idx.prompts.insert(pid.clone());
            if let Some(count) = idx.sessions.get_mut(session) {
                *count += 1;
            } else {
                idx.sessions.insert(sid.clone(), 1);
            }
            self.receipts.push_back((sid, pid));
        } else {
            self.receipts.push_back((SharedStr::new(session), SharedStr::new(prompt)));
            if self.receipts.len() > RECEIPT_INDEX_THRESHOLD {
                self.receipt_index = Some(Box::new(ReceiptIndex::from_receipts(&self.receipts)));
            }
        }
        if self.receipts.len() > 512
            && let Some((old_sid, old_pid)) = self.receipts.pop_front()
        {
            let remove_send = match self.receipt_index.as_deref_mut() {
                Some(idx) => {
                    idx.prompts.remove(old_pid.as_str());
                    let gone = decrement_session(&mut idx.sessions, old_sid.as_str());
                    if gone {
                        shrink_map(&mut idx.sessions);
                    }
                    gone
                }
                None => !self.receipts.iter().any(|(s, _)| s == &old_sid),
            };
            if remove_send {
                self.sends.remove(old_sid.as_str());
            }
        }
        let entry_time = self.entries.get(session).map_or(0, |&(t, _)| t);
        if let Some(slot) = self.sends.get_mut(session) {
            let previous = match *slot {
                SendTime::Accepted { server_activity_at, .. } => server_activity_at,
                SendTime::CaughtUp(time) => time,
            };
            *slot = SendTime::Accepted {
                sent_at,
                server_activity_at: raw.max(previous).max(entry_time),
            };
        } else {
            self.sends.insert(
                session.to_owned(),
                SendTime::Accepted { sent_at, server_activity_at: raw.max(0).max(entry_time) },
            );
        }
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
    fn can_prune_evicted_send(&self, sid: &str, evicted: &HashSet<SharedStr>) -> bool {
        evicted.contains(sid) && !matches!(self.sends.get(sid), Some(SendTime::Accepted { .. }))
    }

    pub(super) fn has_evicted_sends(&self, evicted: &HashSet<SharedStr>) -> (bool, bool) {
        if evicted.is_empty() || !self.has_sends_or_receipts() {
            return (false, false);
        }
        let prune_sends = if evicted.len() < self.sends.len() {
            evicted.iter().any(|id| {
                self.sends
                    .get(id.as_str())
                    .is_some_and(|st| !matches!(st, SendTime::Accepted { .. }))
            })
        } else {
            self.sends.iter().any(|(id, st)| {
                !matches!(st, SendTime::Accepted { .. }) && evicted.contains(id.as_str())
            })
        };
        let prune_receipts = match &self.receipt_index {
            Some(idx) if evicted.len() < idx.sessions.len() => evicted.iter().any(|id| {
                idx.sessions.contains_key(id.as_str())
                    && !matches!(self.sends.get(id.as_str()), Some(SendTime::Accepted { .. }))
            }),
            Some(idx) => {
                idx.sessions.keys().any(|sid| self.can_prune_evicted_send(sid.as_str(), evicted))
            }
            None => self.receipts.iter().any(|(sid, _)| self.can_prune_evicted_send(sid, evicted)),
        };
        (prune_sends, prune_receipts)
    }

    pub(super) fn prune_dead_entries(&mut self, live: &HashSet<SharedStr>) {
        let before = self.entries.len();
        self.entries.retain(|id, _| live.contains(id));
        if self.entries.len() != before {
            self.complete = false;
        }
        shrink_map(&mut self.entries);
    }

    /// Drops settled `sends` and `receipts` only for explicitly evicted sessions (never touching
    /// newly sent sessions not yet in `ServerData::sessions` or unresolved `SendTime::Accepted`
    /// entries).
    pub(super) fn prune_evicted_sends(
        &mut self,
        evicted: &HashSet<SharedStr>,
        prune_sends: bool,
        prune_receipts: bool,
    ) {
        if prune_receipts {
            let sends = &self.sends;
            let index = &mut self.receipt_index;
            self.receipts.retain(|(sid, pid)| {
                let drop_row = evicted.contains(sid.as_str())
                    && !matches!(sends.get(sid.as_str()), Some(SendTime::Accepted { .. }));
                if drop_row && let Some(idx) = index.as_deref_mut() {
                    idx.prompts.remove(pid.as_str());
                    decrement_session(&mut idx.sessions, sid.as_str());
                }
                !drop_row
            });
            let target = self.receipts.len().saturating_add(SHRINK_HEADROOM);
            if self.receipts.capacity() > target.saturating_add(32) {
                self.receipts.shrink_to(target);
            }
            if self.receipts.len() <= RECEIPT_INDEX_THRESHOLD {
                self.receipt_index = None;
            } else if let Some(idx) = &mut self.receipt_index {
                shrink_set(&mut idx.prompts);
                shrink_map(&mut idx.sessions);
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
