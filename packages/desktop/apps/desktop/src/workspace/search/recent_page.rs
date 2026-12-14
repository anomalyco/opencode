//! Recent ranks the shared session records by the last list response. Projects and Customize
//! use the records' live server times (`shell/titlebar/recent-sessions-model.ts:397-417`,
//! `sidebar-organized.tsx:238-251`, `sidebar-customized.tsx:190-275`).

use std::cell::Cell;
use std::collections::{HashMap, HashSet, VecDeque};
use std::hash::{Hash, Hasher};
use std::sync::Arc;
use std::time::Duration;
use rune::time::Instant;
use opencode_kit::client::Request;
use opencode_kit::model::{OptTimestamp, SessionInfo, SharedStr};
use serde_json::Value;
use crate::{App, Source};

/// Per-server clean-check stamp for `prune_sessions_on_reclaim`: skips O(N) family-graph builds
/// when `sessions_structural_version`, `tabs_version`, and the kept-set inputs are unchanged.
#[derive(Clone, Copy, PartialEq, Eq)]
struct CleanReclaimStamp {
    sessions_structural: (u64, u64),
    tabs_version: (u64, u64),
    kept_set_digest: u64,
}

#[derive(Clone, Default)]
pub struct Page {
    /// Indexed `(active_ms, idle_ms)` per session from the latest listed page, sharing
    /// `SessionInfo::id`'s `Arc<str>` instead of duplicating two `HashMap<String, i64>` tables.
    entries: HashMap<Arc<str>, (i64, i64)>,
    range: Option<(i64, i64)>,
    sends: HashMap<String, SendTime>,
    receipts: VecDeque<(String, String)>,
    clean_reclaim: Cell<Option<CleanReclaimStamp>>,
}

/// `createSessionRecency` (packages/app/src/runtime/server/data.ts:95-98,139-188).
/// After catch-up, keep the server's time as a floor for a stale page.
#[derive(Clone, Copy)]
enum SendTime {
    Accepted { sent_at: i64, server_updated_at: i64 },
    CaughtUp(i64),
}

impl Page {
    /// Approximate heap bytes owned by this page (deduplicating shared `Arc<str>` session IDs).
    pub(crate) fn estimated_bytes(&self, seen: &mut HashSet<usize>) -> usize {
        let mut n = self.entries.capacity().saturating_mul(size_of::<Arc<str>>() + size_of::<(i64, i64)>() + 1)
            .saturating_add(self.sends.capacity().saturating_mul(size_of::<String>() + size_of::<SendTime>() + 1))
            .saturating_add(self.receipts.capacity().saturating_mul(size_of::<(String, String)>()));
        for k in self.entries.keys() { if !k.is_empty() && seen.insert(Arc::as_ptr(k).cast::<()>().addr()) { n = n.saturating_add(k.len()); } }
        for k in self.sends.keys() { n = n.saturating_add(k.capacity()); }
        for (s, p) in &self.receipts { n = n.saturating_add(s.capacity()).saturating_add(p.capacity()); }
        n
    }

    fn listed(&mut self, list: &[SessionInfo]) {
        self.entries.clear();
        let target = list.len().saturating_add(SHRINK_HEADROOM);
        if self.entries.capacity() > target.saturating_add(32) { self.entries.shrink_to(target); }
        for session in list {
            self.observe(session);
            self.entries.insert(session.id.clone_arc(), (session.active_ms(), session.idle.unwrap_or(0)));
        }
        let mut min = i64::MAX;
        let mut max = i64::MIN;
        for &(t, _) in self.entries.values() {
            min = min.min(t);
            max = max.max(t);
        }
        self.range = (!self.entries.is_empty()).then_some((min, max));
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
        let Some(&(indexed_updated, indexed_idle)) = self.entries.get(session.id.as_str()) else {
            return session.active_ms();
        };
        if session.idle.unwrap_or(0) > indexed_idle {
            session.active_ms()
        } else {
            indexed_updated
        }
    }

    pub fn would_observe(&self, session: &SessionInfo) -> bool {
        matches!(self.sends.get(session.id.as_str()), Some(SendTime::Accepted { server_updated_at, .. }) if session.active_ms() > *server_updated_at)
    }

    pub fn observe(&mut self, session: &SessionInfo) {
        if let Some(state) = self.sends.get_mut(session.id.as_str())
            && let SendTime::Accepted { server_updated_at, .. } = *state
            && session.active_ms() > server_updated_at {
            *state = SendTime::CaughtUp(session.active_ms());
        }
    }

    fn accepted(&mut self, session: &str, prompt: &str, sent_at: i64, raw: i64) -> bool {
        // The enqueue and HTTP receipt can land in either order, even across a list reload.
        if self.receipts.iter().any(|(_, id)| id == prompt) { return false; }
        self.receipts.push_back((session.to_owned(), prompt.to_owned()));
        if self.receipts.len() > 512 && let Some((old, _)) = self.receipts.pop_front()
            && !self.receipts.iter().any(|(session, _)| session == &old) {
            self.sends.remove(&old);
        }
        let previous = match self.sends.get(session) {
            Some(SendTime::Accepted { server_updated_at, .. }) => *server_updated_at,
            Some(SendTime::CaughtUp(time)) => *time,
            None => 0,
        };
        let server_updated_at = raw.max(previous).max(self.entries.get(session).map_or(0, |&(t, _)| t));
        self.sends.insert(session.to_owned(), SendTime::Accepted { sent_at, server_updated_at });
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
            (Some(&(indexed_updated, indexed_idle)), _) => {
                if session.idle.unwrap_or(0) > indexed_idle {
                    session.active_ms()
                } else {
                    indexed_updated
                }
            }
            (None, Some((oldest, newest))) if session.created <= newest => session.active_ms().min(oldest),
            _ => session.active_ms(),
        };
        self.project(session.id.as_str(), snapshot)
    }
}

/// `recentReloadsOn`, recent-sessions-model.ts (#64503): reload page one only when a new root
/// session is created. Other changes (run ends, renames, archive) reach rows through live events.
pub fn reloads_on(ty: &str, data: &Value) -> bool {
    ty == "session.created" && data["parentID"].is_null()
}

/// One trailing-edge reload per server (`recent-sessions.tsx:133-146,319-322,334-344`).
#[derive(Default)]
pub enum Reload {
    #[default]
    BeforeFirstPage,
    Idle,
    Scheduled(Instant),
    /// Older listed roots were pruned while this server was parked (0-tab cap); refetch the full
    /// page once this server becomes the window's active foreground server.
    Truncated,
}
enum Event { Invalidate, Truncate, Poll { foreground: bool }, Refresh, Listed }
enum Effect { None, Wake(Duration), Fetch }

impl Reload {
    fn step(&mut self, event: Event, now: Instant) -> Effect {
        match event {
            Event::Invalidate | Event::Refresh | Event::Truncate if matches!(self, Self::BeforeFirstPage) => (),
            Event::Listed if matches!(self, Self::BeforeFirstPage | Self::Truncated) => *self = Self::Idle,
            Event::Listed => (),
            Event::Truncate => if matches!(self, Self::Idle) { *self = Self::Truncated; },
            Event::Invalidate => *self = Self::Scheduled(now + Duration::from_millis(250)),
            Event::Refresh => *self = Self::Idle,
            Event::Poll { foreground } => match *self {
                Self::BeforeFirstPage | Self::Idle => (),
                Self::Truncated if foreground => { *self = Self::Idle; return Effect::Fetch; }
                Self::Truncated => (),
                Self::Scheduled(at) if now < at => return Effect::Wake(at - now),
                Self::Scheduled(_) => { *self = Self::Idle; return Effect::Fetch; }
            },
        }
        Effect::None
    }
}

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
const PARKED_NO_TAB_MAX_ROOTS: usize = 250;
const PARKED_NO_TAB_MAX_SESSIONS: usize = 250;

/// Ceiling on unread root session pinning outside `SESSION_INDEX_LIMIT` so large historical unread
/// backlogs cannot pin unbounded rows in `ServerData::sessions`.
const MAX_UNREAD_ROOT_PINS: usize = opencode_kit::client::SESSION_INDEX_LIMIT;

#[derive(Clone, Copy)]
struct PrunePolicy {
    max_sessions: usize,
    max_roots: usize,
    /// When `true` (`Maintenance` / `FullRest` / tab close), drop unreferenced completed subagents
    /// even while total session count is at or below `max_sessions`, while preserving 100% of
    /// every open tab's, running session's, and resident transcript's subagent tree.
    prune_orphan_subagents: bool,
    /// Whether window-global Recent "Show more" expansion applies (false for 0-tab parked servers).
    honor_recent_revealed: bool,
}

impl PrunePolicy {
    const fn listed() -> Self {
        Self { max_sessions: MAX_RETAINED_SESSIONS, max_roots: MAX_RETAINED_ROOTS, prune_orphan_subagents: false, honor_recent_revealed: true }
    }

    const fn reclaim(parked_zero_tab: bool) -> Self {
        if parked_zero_tab {
            Self { max_sessions: PARKED_NO_TAB_MAX_SESSIONS, max_roots: PARKED_NO_TAB_MAX_ROOTS, prune_orphan_subagents: true, honor_recent_revealed: false }
        } else {
            Self { max_sessions: MAX_RETAINED_SESSIONS, max_roots: MAX_RETAINED_ROOTS, prune_orphan_subagents: true, honor_recent_revealed: true }
        }
    }
}

/// Cycle-safe, arbitrary-depth ancestor membership test shared with `memory_reclaim/keep.rs`.
/// Returns `true` if `cur` or any transitive `parent_of` ancestor belongs to `seeds` (including an
/// unloaded seed parent ID whose own `SessionInfo` has not landed yet). Zero heap allocation for
/// chains of depth `<= 16`.
pub(crate) fn has_ancestor_in<'s, 'k>(
    mut cur: &'s str,
    seeds: &HashSet<&'k str>,
    mut parent_of: impl FnMut(&str) -> Option<&'s str>,
) -> bool {
    const INLINE_CAP: usize = 16;
    let mut inline: [&str; INLINE_CAP] = [""; INLINE_CAP];
    let mut len = 0usize;
    while len < INLINE_CAP {
        if seeds.contains(cur) { return true; }
        if inline[..len].contains(&cur) { return false; }
        inline[len] = cur;
        len += 1;
        let Some(p) = parent_of(cur) else { return false };
        cur = p;
    }
    let mut seen: HashSet<&str> = HashSet::with_capacity(INLINE_CAP * 2);
    seen.extend(inline);
    loop {
        if seeds.contains(cur) { return true; }
        if !seen.insert(cur) { return false; }
        let Some(p) = parent_of(cur) else { return false };
        cur = p;
    }
}

fn mark_family<'a>(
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

/// Slack above `floor` that triggers `shrink_to` to reclaim excess `sessions` capacity.
const SHRINK_TRIGGER_SLACK: usize = 64;

/// Extra slots left by `shrink_to` so subsequent live pushes do not immediately reallocate.
const SHRINK_HEADROOM: usize = 16;

/// Marks the full transitive ancestor chain of every protected index in `protected`.
/// Stopping at an already-marked parent is cycle-safe and strictly `O(N)` because the outer loop
/// visits every initially-protected node and each newly-marked node is walked immediately.
fn mark_ancestors(parent_idx: &[Option<usize>], protected: &mut [bool]) {
    for start in 0..parent_idx.len() {
        if !protected[start] { continue; }
        let mut cur = start;
        while let Some(p_idx) = parent_idx[cur] {
            if protected[p_idx] { break; }
            protected[p_idx] = true;
            cur = p_idx;
        }
    }
}

impl App {
    /// Replace the page, dropping active roots that vanished from it (archived or deleted while
    /// disconnected) unless open in a tab or active route, which are re-verified via `Lookup`,
    /// then pruning excess stale unreferenced rows above [`MAX_RETAINED_SESSIONS`].
    pub(crate) fn sessions_listed(&mut self, mut list: Vec<SessionInfo>) {
        let prev_listed: HashSet<Arc<str>> = self.recent_page.entries.keys().cloned().collect();
        let incoming_len = list.len();
        let complete = incoming_len < opencode_kit::client::SESSION_INDEX_LIMIT;
        let viewed: HashMap<Arc<str>, OptTimestamp> = self.sessions.iter().map(|s| (s.id.clone_arc(), s.viewed)).collect();
        for info in &mut list {
            if let Some((existing_id, &old)) = viewed.get_key_value(info.id.as_str()) {
                info.id = SharedStr::from(Arc::clone(existing_id));
                info.viewed = info.viewed.max(old);
            }
        }
        self.recent_page.listed(&list);
        let new_oldest = self.recent_page.range.map(|(min, _)| min);
        self.recent_reload.step(Event::Listed, Instant::now());
        let here = crate::servers::runtime::active(self).clone();
        let mut verify = Vec::new();
        for old in self.sessions.drain(..) {
            if self.recent_page.entries.contains_key(old.id.as_str()) { continue; }
            let vanished = old.parent.is_none()
                && !old.is_archived()
                && prev_listed.contains(old.id.as_str())
                && (complete || new_oldest.is_some_and(|oldest| old.active_ms() >= oldest));
            if vanished {
                let open = self.tabs.iter().any(|t| !t.is_draft() && t.server == here && t.id == old.id)
                    || matches!(&*self.route, crate::Route::Session { id, server } if server == &here && *id == old.id);
                if !open { continue; }
                verify.push(old.id.to_string());
            }
            list.push(old);
        }
        self.prune_stale_sessions(&here, incoming_len, &verify, &mut list);
        let floor = list.len().max(MIN_SHRINK_CAPACITY);
        if list.capacity() > floor.saturating_add(SHRINK_TRIGGER_SLACK) {
            list.shrink_to(floor.saturating_add(SHRINK_HEADROOM));
        }
        *self.sessions = list;
        self.prune_recent_page_entries();
        if let Source::Live { requests: Some(r), .. } = &*self.source {
            for id in verify { r.send(Request::Lookup(id)).ok(); }
        }
        self.note_tab_titles();
    }

    /// Prunes unreferenced stale rows in the currently checked-out `ServerData::sessions` during
    /// `memory_reclaim` (`Maintenance` / `FullRest`) and tab close without bumping tracked cells
    /// when nothing is evicted. Caps 0-tab parked servers at `250` root sessions while preserving
    /// 100% of open tabs, their subagent trees, pins, running sessions, and archived-peek rows.
    fn clean_reclaim_stamp(&self, here: &opencode_kit::servers::ServerKey, win_id: &str, parked_zero_tab: bool) -> CleanReclaimStamp {
        let mut h = rustc_hash::FxHasher::default();
        let cv = |id: u64, ver: u64| (id, ver);
        (
            here.as_str(), parked_zero_tab, self.live(), crate::shell::navigation::subagents::enabled(self),
            cv(rune::Tracked::id(&self.route), rune::Tracked::version(&self.route)),
            cv(rune::Tracked::id(&self.opening), rune::Tracked::version(&self.opening)),
            cv(rune::Tracked::id(&self.running), rune::Tracked::version(&self.running)),
            cv(rune::Tracked::id(&self.pending), rune::Tracked::version(&self.pending)),
            cv(rune::Tracked::id(&self.requests), rune::Tracked::version(&self.requests)),
        ).hash(&mut h);
        (
            cv(rune::Tracked::id(&self.inboxes), rune::Tracked::version(&self.inboxes)),
            cv(rune::Tracked::id(&self.unsent), rune::Tracked::version(&self.unsent)),
            cv(rune::Tracked::id(&self.stops), rune::Tracked::version(&self.stops)),
            cv(rune::Tracked::id(&self.queue.starts), rune::Tracked::version(&self.queue.starts)),
            cv(rune::Tracked::id(&self.recent_page), rune::Tracked::version(&self.recent_page)),
            self.project_state.recent.revealed, self.project_state.recent.pins.len(),
        ).hash(&mut h);
        (
            (self.kernel.slots.cell_id(&crate::tabs::pins::PINS), self.kernel.slots.version(&crate::tabs::pins::PINS)),
            (self.kernel.slots.cell_id(&crate::shell::navigation::NEW_NAV), self.kernel.slots.version(&crate::shell::navigation::NEW_NAV)),
            (self.kernel.slots.cell_id(&crate::subagents::SHELLS), self.kernel.slots.version(&crate::subagents::SHELLS)),
            (self.kernel.slots.cell_id(&crate::session_menu::MENUS), self.kernel.slots.try_untracked(&crate::session_menu::MENUS).map_or(0, |m| m.unread_generation())),
            crate::session_menu::unread::current_generation(),
        ).hash(&mut h);
        let mix = |acc: (u64, u64), s: &str| {
            let mut x = rustc_hash::FxHasher::default();
            x.write(s.as_bytes());
            let v = x.finish();
            (acc.0 ^ v, acc.1.wrapping_add(v))
        };
        let pins_sig = self.project_state.recent.pins.iter().fold((0u64, 0u64), |a, k| mix(a, k));
        let transcripts = rune::Tracked::untracked(&self.transcripts);
        let tr_sig = transcripts.keys().fold((0u64, 0u64), |a, k| mix(a, k));
        let arch = self.inbox_archived();
        let arch_sig = arch.iter().take(crate::inbox_model::ARCHIVED_LIMIT).fold((0u64, 0u64), |a, s| mix(a, &s.id));
        let other_shown = crate::windows::other_windows_shown(win_id, here);
        let other_sig = other_shown.iter().fold((0u64, 0u64), |a, id| mix(a, id));
        (pins_sig, transcripts.len(), tr_sig, arch.len(), arch_sig, other_shown.len(), other_sig).hash(&mut h);
        CleanReclaimStamp {
            sessions_structural: crate::session_cost::sessions_structural_version(self),
            tabs_version: cv(rune::Tracked::id(&self.tabs), rune::Tracked::version(&self.tabs)),
            kept_set_digest: h.finish(),
        }
    }

    pub(crate) fn prune_sessions_on_reclaim(&mut self, parked_zero_tab: bool) -> bool {
        let here = crate::servers::runtime::active(self).clone();
        let win_id = rune::Tracked::untracked(&self.window).id.clone();
        if crate::windows::any_other_window_unreported(&win_id) { return false; }
        let stamp = self.clean_reclaim_stamp(&here, &win_id, parked_zero_tab);
        if rune::Tracked::untracked(&self.recent_page).clean_reclaim.get() == Some(stamp) { return false; }
        let policy = PrunePolicy::reclaim(parked_zero_tab);
        let (keep, evicted_root) = {
            let list = rune::Tracked::untracked(&self.sessions);
            let Some(keep) = self.compute_session_keep_mask(&here, 0, &[], list, policy) else {
                rune::Tracked::untracked(&self.recent_page).clean_reclaim.set(Some(stamp));
                return false;
            };
            if keep.iter().all(|&k| k) {
                rune::Tracked::untracked(&self.recent_page).clean_reclaim.set(Some(stamp));
                return false;
            }
            let evicted_root = list.iter().enumerate().any(|(i, s)| !keep[i] && s.parent.is_none() && !s.is_archived());
            (keep, evicted_root)
        };
        let mut i = 0usize;
        self.sessions.retain(|_| { let k = keep[i]; i += 1; k });
        let min_cap = if parked_zero_tab { MIN_SHRINK_CAPACITY.min(PARKED_NO_TAB_MAX_SESSIONS) } else { MIN_SHRINK_CAPACITY };
        let floor = self.sessions.len().max(min_cap);
        if self.sessions.capacity() > floor.saturating_add(SHRINK_TRIGGER_SLACK) {
            self.sessions.shrink_to(floor.saturating_add(SHRINK_HEADROOM));
        }
        let dropped_recent = self.prune_recent_page_entries();
        if parked_zero_tab && (evicted_root || dropped_recent) {
            self.recent_reload.step(Event::Truncate, Instant::now());
        }
        self.session_search.invalidate();
        let after = self.clean_reclaim_stamp(&here, &win_id, parked_zero_tab);
        rune::Tracked::untracked(&self.recent_page).clean_reclaim.set(Some(after));
        true
    }

    /// Drops evicted session IDs from `recent_page.{entries, sends, receipts}` while keeping `range`
    /// intact, skipping any mutation to `Tracked<Page>` when all entries still survive.
    fn prune_recent_page_entries(&mut self) -> bool {
        let (pe, ps, pr) = {
            let p = rune::Tracked::untracked(&self.recent_page);
            if p.entries.is_empty() && p.sends.is_empty() && p.receipts.is_empty() { (false, false, false) } else {
                let live: HashSet<&str> = rune::Tracked::untracked(&self.sessions).iter().map(|s| s.id.as_str()).collect();
                (p.entries.keys().any(|id| !live.contains(&**id)), p.sends.keys().any(|id| !live.contains(id.as_str())), p.receipts.iter().any(|(s, _)| !live.contains(s.as_str())))
            }
        };
        if !pe && !ps && !pr { return false; }
        let live: HashSet<Arc<str>> = rune::Tracked::untracked(&self.sessions).iter().map(|s| s.id.clone_arc()).collect();
        let p = &mut *self.recent_page;
        if pe { p.entries.retain(|id, _| live.contains(id)); let t = p.entries.len().saturating_add(SHRINK_HEADROOM); if p.entries.capacity() > t.saturating_add(32) { p.entries.shrink_to(t); } }
        if ps { p.sends.retain(|id, _| live.contains(id.as_str())); let t = p.sends.len().saturating_add(SHRINK_HEADROOM); if p.sends.capacity() > t.saturating_add(32) { p.sends.shrink_to(t); } }
        if pr { p.receipts.retain(|(s, _)| live.contains(s.as_str())); let t = p.receipts.len().saturating_add(SHRINK_HEADROOM); if p.receipts.capacity() > t.saturating_add(32) { p.receipts.shrink_to(t); } }
        pe
    }

    /// Bounds monotonic `ServerData::sessions` growth across long multi-server runs by trimming
    /// unreferenced stale rows (completed subagents first, then aged archived roots beyond
    /// `ARCHIVED_LIMIT`, while keeping an independent [`MAX_RETAINED_ROOTS`] active-root budget)
    /// whenever `list.len()` exceeds [`MAX_RETAINED_SESSIONS`]. Skips trimming during the brief
    /// multi-window startup gap while a sibling window has not yet reported its shown tabs/route.
    fn prune_stale_sessions(
        &self, here: &opencode_kit::servers::ServerKey, incoming_len: usize, verify: &[String], list: &mut Vec<SessionInfo>,
    ) {
        let Some(keep) = self.compute_session_keep_mask(here, incoming_len, verify, list, PrunePolicy::listed()) else { return };
        let mut i = 0usize;
        list.retain(|_| { let k = keep[i]; i += 1; k });
    }

    fn compute_session_keep_mask(
        &self,
        here: &opencode_kit::servers::ServerKey,
        incoming_len: usize,
        verify: &[String],
        list: &[SessionInfo],
        policy: PrunePolicy,
    ) -> Option<Vec<bool>> {
        let len = list.len();
        let win_id = &rune::Tracked::untracked(&self.window).id;
        if crate::windows::any_other_window_unreported(win_id) {
            return None;
        }
        if len <= policy.max_sessions
            && (!policy.prune_orphan_subagents || !list.iter().any(|s| s.parent.is_some()))
        {
            return None;
        }
        let other_shown = crate::windows::other_windows_shown(win_id, here);
        let has_manual_unread = self
            .kernel
            .slots
            .try_untracked(&crate::session_menu::MENUS)
            .is_some_and(|m| m.unread_generation() != 0);
        let recent_page = rune::Tracked::untracked(&self.recent_page);
        let tabs = rune::Tracked::untracked(&self.tabs);
        let route = rune::Tracked::untracked(&self.route);
        let opening = rune::Tracked::untracked(&self.opening);
        let running = rune::Tracked::untracked(&self.running);
        let pending = rune::Tracked::untracked(&self.pending);
        let requests = rune::Tracked::untracked(&self.requests);
        let inboxes = rune::Tracked::untracked(&self.inboxes);
        let unsent = rune::Tracked::untracked(&self.unsent);
        let transcripts = rune::Tracked::untracked(&self.transcripts);
        let stops = rune::Tracked::untracked(&self.stops);
        let starts = rune::Tracked::untracked(&self.queue.starts);

        let mut id_to_idx: HashMap<&str, usize> = HashMap::with_capacity(len);
        for (i, s) in list.iter().enumerate() { id_to_idx.entry(s.id.as_str()).or_insert(i); }
        let parent_idx: Vec<Option<usize>> = list.iter().map(|s| s.parent.as_deref().and_then(|p| id_to_idx.get(p).copied())).collect();
        let mut protected = vec![false; len];
        let mut family_seeds = vec![false; len];
        let mut family_seed_ids: HashSet<&str> = HashSet::new();
        protected[..incoming_len.min(len)].fill(true);
        let pins = self.kernel.slots.try_untracked(&crate::tabs::pins::PINS);
        let nav = self.kernel.slots.try_untracked(&crate::shell::navigation::NEW_NAV);
        let shells = self.kernel.slots.try_untracked(&crate::subagents::SHELLS);
        let mark_one = |id: &str, prot: &mut [bool]| { if let Some(&idx) = id_to_idx.get(id) { prot[idx] = true; } };
        for tab in tabs {
            if !tab.is_draft() && tab.server == *here { mark_family(&tab.id, &id_to_idx, &mut protected, &mut family_seeds, &mut family_seed_ids); }
        }
        if let Some(pins) = pins {
            for r in pins.doc.refs() {
                if r.server == *here { mark_family(&r.session_id, &id_to_idx, &mut protected, &mut family_seeds, &mut family_seed_ids); }
            }
        }
        if let Some(nav) = nav {
            for key in nav.groups.doc.membership.keys() {
                if let Some((srv, id)) = key.split_once('\0') && srv == here.as_str() { mark_one(id, &mut protected); }
            }
        }
        for key in &self.project_state.recent.pins {
            if let Some((srv, id)) = key.split_once('\0') && srv == here.as_str() { mark_family(id, &id_to_idx, &mut protected, &mut family_seeds, &mut family_seed_ids); }
        }
        for id in &other_shown { mark_family(id, &id_to_idx, &mut protected, &mut family_seeds, &mut family_seed_ids); }
        if let crate::Route::Session { id, server } = route && server == here {
            mark_family(id, &id_to_idx, &mut protected, &mut family_seeds, &mut family_seed_ids);
        }
        if let Some(opening) = opening.as_ref() {
            mark_family(&opening.id, &id_to_idx, &mut protected, &mut family_seeds, &mut family_seed_ids);
            if let crate::Route::Session { id, server } = &opening.from && server == here {
                mark_family(id, &id_to_idx, &mut protected, &mut family_seeds, &mut family_seed_ids);
            }
        }
        for id in running { mark_family(id, &id_to_idx, &mut protected, &mut family_seeds, &mut family_seed_ids); }
        for p in pending { mark_one(p.session(), &mut protected); }
        for (sid, _) in requests { mark_one(sid, &mut protected); }
        for (sid, inbox) in inboxes {
            if !inbox.items.is_empty() || inbox.compaction.is_some() { mark_one(sid, &mut protected); }
        }
        for sid in unsent.session_ids() { mark_one(sid, &mut protected); }
        for id in verify { mark_one(id, &mut protected); }
        for sid in transcripts.keys() { mark_family(sid, &id_to_idx, &mut protected, &mut family_seeds, &mut family_seed_ids); }
        if let Some(shells) = shells {
            for sh in shells.running() { mark_one(&sh.session, &mut protected); }
            match &shells.activity.panel {
                crate::subagents::activity::Panel::Shell { shell, .. } => mark_family(&shell.session, &id_to_idx, &mut protected, &mut family_seeds, &mut family_seed_ids),
                crate::subagents::activity::Panel::Script { script, .. } => mark_family(&script.session, &id_to_idx, &mut protected, &mut family_seeds, &mut family_seed_ids),
                _ => {}
            }
            for key in shells.activity.stopping.keys() { mark_one(key, &mut protected); }
            let scope = if self.live() { here.as_str() } else { "" };
            if let Some(tracker) = shells.jobs.get(scope) {
                for job in tracker.running() {
                    mark_one(job.owner(), &mut protected);
                    mark_one(&job.session_id, &mut protected);
                }
            }
        }
        for (i, s) in list.iter().enumerate() {
            if !protected[i] && (stops.has(&s.id) || starts.has(&s.id)) { protected[i] = true; }
        }
        let arch_limit = crate::inbox_model::ARCHIVED_LIMIT;
        for a in self.inbox_archived().iter().take(arch_limit) { mark_one(&a.id, &mut protected); }
        let mut archived_roots: Vec<usize> = (0..len).filter(|&i| list[i].parent.is_none() && list[i].is_archived()).collect();
        if archived_roots.len() > arch_limit {
            archived_roots.select_nth_unstable_by_key(arch_limit, |&i| {
                let s = &list[i];
                (std::cmp::Reverse(s.archived().unwrap_or(0)), std::cmp::Reverse(s.active_ms()), i)
            });
            archived_roots.truncate(arch_limit);
        }
        for i in archived_roots { protected[i] = true; }
        // Cycle-safe, arbitrary-depth O(N) family traversal: resolve each loaded seed up to its
        // topmost loaded ancestor (also recording any unloaded parent ID into `family_seed_ids`),
        // then memoize ancestor reachability across all nodes so descendants at any depth or under
        // an unloaded open/running/pinned parent stay 100% protected.
        let mut family_roots = vec![false; len];
        let mut walked = vec![false; len];
        for start in 0..len {
            if !family_seeds[start] { continue; }
            family_roots[start] = true;
            let mut cur = start;
            while let Some(p) = parent_idx[cur] {
                if walked[cur] { break; }
                walked[cur] = true;
                cur = p;
            }
            family_roots[cur] = true;
            if let Some(missing_parent) = list[cur].parent.as_deref() {
                family_seed_ids.insert(missing_parent);
            }
        }
        // State codes: 0 = unknown, 1 = visiting (cycle guard), 2 = outside family, 3 = in family.
        let mut state = vec![0u8; len];
        for i in 0..len {
            if family_roots[i] || family_seed_ids.contains(list[i].id.as_str()) { state[i] = 3; }
        }
        let mut path: Vec<usize> = Vec::new();
        for start in 0..len {
            if state[start] != 0 { continue; }
            path.clear();
            let mut cur = start;
            let verdict = loop {
                if state[cur] == 3 { break 3u8; }
                if state[cur] == 2 || state[cur] == 1 { break 2u8; }
                if list[cur].parent.as_deref().is_some_and(|p| family_seed_ids.contains(p)) {
                    path.push(cur);
                    break 3u8;
                }
                state[cur] = 1;
                path.push(cur);
                match parent_idx[cur] { Some(p) => cur = p, None => break 2u8 }
            };
            for &node in &path { state[node] = verdict; }
        }
        for i in 0..len { if state[i] == 3 { protected[i] = true; } }
        mark_ancestors(&parent_idx, &mut protected);
        // Bound unread root pinning outside `SESSION_INDEX_LIMIT` (and within `policy.max_roots` on
        // 0-tab parked servers), prioritizing manual unread marks before recency-ordered auto unread.
        let unread_cap = policy.max_roots.min(MAX_UNREAD_ROOT_PINS);
        let is_manual_unread = |id: &str| has_manual_unread && crate::session_menu::unread::manual(self, here, id);
        let protected_unread = (0..len)
            .filter(|&i| protected[i] && list[i].parent.is_none() && ((!list[i].is_archived() && list[i].unread()) || is_manual_unread(&list[i].id)))
            .count();
        let unread_budget = unread_cap.saturating_sub(protected_unread);
        if unread_budget > 0 {
            let mut unread_roots: Vec<(bool, usize)> = (0..len)
                .filter_map(|i| {
                    if protected[i] || list[i].parent.is_some() { return None; }
                    let manual = is_manual_unread(&list[i].id);
                    (manual || (!list[i].is_archived() && list[i].unread())).then_some((manual, i))
                })
                .collect();
            if unread_roots.len() > unread_budget {
                unread_roots.select_nth_unstable_by_key(unread_budget, |&(manual, i)| {
                    (std::cmp::Reverse(manual), std::cmp::Reverse(recent_page.time(&list[i])), list[i].id.as_str(), i)
                });
                unread_roots.truncate(unread_budget);
            }
            for (_, i) in unread_roots { protected[i] = true; }
        }
        // Honor expanded Recent "Show more" rows in the sidebar's exact sort order.
        if policy.honor_recent_revealed && self.project_state.recent.revealed > 0 {
            let recent_visible = crate::view::sidebar::recent::VISIBLE.saturating_add(self.project_state.recent.revealed);
            let mut active_roots: Vec<usize> = (0..len).filter(|&i| list[i].parent.is_none() && !list[i].is_archived()).collect();
            if active_roots.len() > recent_visible {
                active_roots.select_nth_unstable_by_key(recent_visible, |&i| (std::cmp::Reverse(recent_page.time(&list[i])), list[i].id.as_str(), i));
                active_roots.truncate(recent_visible);
            }
            for i in active_roots { protected[i] = true; }
        }
        // Separate unarchived-root budget so large protected subagent trees cannot starve older
        // active roots out of memory (capped to `250` on 0-tab parked servers).
        let protected_active_roots = (0..len).filter(|&i| protected[i] && list[i].parent.is_none() && !list[i].is_archived()).count();
        let root_budget = policy.max_roots.saturating_sub(protected_active_roots);
        if root_budget > 0 {
            let mut extra_roots: Vec<usize> = (0..len).filter(|&i| !protected[i] && list[i].parent.is_none() && !list[i].is_archived()).collect();
            if extra_roots.len() > root_budget {
                extra_roots.select_nth_unstable_by_key(root_budget, |&i| (std::cmp::Reverse(recent_page.time(&list[i])), list[i].id.as_str(), i));
                extra_roots.truncate(root_budget);
            }
            for i in extra_roots { protected[i] = true; }
        }
        // Fill remaining capacity with archived roots and completed children. Reclaim
        // keeps children of explicitly expanded parents even without an open tab, but
        // unlike open tabs these branches still count against the session budget.
        let protected_count = protected.iter().filter(|&&k| k).count();
        let extra_budget = policy.max_sessions.saturating_sub(protected_count);
        if extra_budget > 0 {
            let expanded: HashSet<_> = crate::shell::navigation::subagents::expanded(self, here).collect();
            let mut unprotected: Vec<usize> = (0..len)
                .filter(|&i| {
                    !protected[i]
                        && ((list[i].parent.is_none() && list[i].is_archived())
                            || list[i].parent.as_deref().is_some_and(|p| expanded.contains(p))
                            || (!policy.prune_orphan_subagents
                                && (list[i].parent.is_some() || list[i].is_archived())))
                })
                .collect();
            if unprotected.len() > extra_budget {
                unprotected.select_nth_unstable_by_key(extra_budget, |&i| {
                    let s = &list[i];
                    let tier: u8 = if s.parent.is_some() { 2 } else { 1 };
                    (tier, std::cmp::Reverse(s.active_ms()), i)
                });
                unprotected.truncate(extra_budget);
            }
            let mut added_child = false;
            for i in unprotected {
                protected[i] = true;
                added_child |= parent_idx[i].is_some();
            }
            // Re-walk ancestors when any subagent entered via `extra_budget` so a grandchild is
            // never retained without its parent (`session.deleted` cascade stays intact).
            if added_child {
                mark_ancestors(&parent_idx, &mut protected);
            }
        }
        Some(protected)
    }

    pub(crate) fn schedule_recent_reload(&mut self) {
        self.recent_reload.step(Event::Invalidate, Instant::now());
    }

    pub(crate) fn prompt_accepted(&mut self, session: &str, prompt: &str) -> bool {
        let raw = self.session(session).map_or(0, SessionInfo::active_ms);
        self.recent_page.accepted(session, prompt, *self.now_ms, raw)
    }

    pub(crate) fn refresh_recent(&mut self) {
        self.recent_reload.step(Event::Refresh, Instant::now());
    }

    pub(crate) fn poll_recent_reload(&mut self, tx: &mut rune::Tx) {
        thread_local! {
            static ARMED_RELOAD: std::cell::RefCell<Vec<(String, u64, Instant, f64)>> =
                const { std::cell::RefCell::new(Vec::new()) };
        }
        let now = Instant::now();
        let token = crate::windows::peer::token(self);
        let target = match self.recent_reload {
            Reload::Scheduled(at) if now < at => Some(at),
            _ => None,
        };
        let foreground = *crate::servers::runtime::active(self) == crate::servers::runtime::desired(self);
        match self.recent_reload.step(Event::Poll { foreground }, now) {
            Effect::Wake(delay) => {
                let clock = *self.clock;
                let due = target.unwrap_or_else(|| now + delay);
                let win = self.window.id.as_str();
                let already = ARMED_RELOAD.with(|v| {
                    let mut entries = v.borrow_mut();
                    if let Some(slot) = entries.iter_mut().find(|(id, tok, _, _)| id == win && *tok == token) {
                        if slot.2 == due && slot.3 > clock + 1e-3 && slot.3 - clock <= delay.as_secs_f64() + 0.5 {
                            return true;
                        }
                        slot.2 = due;
                        slot.3 = clock + delay.as_secs_f64();
                        return false;
                    }
                    if entries.len() >= 16 {
                        entries.retain(|(_, _, d, _)| *d > now);
                    }
                    entries.push((win.to_owned(), token, due, clock + delay.as_secs_f64()));
                    false
                });
                if !already {
                    tx.wake_after(delay);
                }
            }
            Effect::Fetch => {
                let win = self.window.id.as_str();
                ARMED_RELOAD.with(|v| { let mut e = v.borrow_mut(); if !e.is_empty() { e.retain(|(id, tok, _, _)| !(id == win && *tok == token)); } });
                if let Source::Live { requests: Some(r), .. } = &*self.source { r.send(Request::Sessions { epoch: 0 }).ok(); }
            }
            Effect::None => {
                let win = self.window.id.as_str();
                ARMED_RELOAD.with(|v| { let mut e = v.borrow_mut(); if !e.is_empty() { e.retain(|(id, tok, _, _)| !(id == win && *tok == token)); } });
            }
        }
    }
}
