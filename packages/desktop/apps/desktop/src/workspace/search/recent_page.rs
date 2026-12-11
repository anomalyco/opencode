//! Recent ranks the shared session records by the last list response. Projects and Customize
//! use the records' live server times (`shell/titlebar/recent-sessions-model.ts:397-417`,
//! `sidebar-organized.tsx:238-251`, `sidebar-customized.tsx:190-275`).

use std::collections::{HashMap, HashSet, VecDeque};
use std::sync::Arc;
use std::time::Duration;
use rune::time::Instant;
use opencode_kit::client::Request;
use opencode_kit::model::{OptTimestamp, SessionInfo, SharedStr};
use serde_json::Value;
use crate::{App, Source};

#[derive(Clone, Default)]
pub struct Page {
    /// Indexed `(active_ms, idle_ms)` per session from the latest listed page, sharing
    /// `SessionInfo::id`'s `Arc<str>` instead of duplicating two `HashMap<String, i64>` tables.
    entries: HashMap<Arc<str>, (i64, i64)>,
    range: Option<(i64, i64)>,
    sends: HashMap<String, SendTime>,
    receipts: VecDeque<(String, String)>,
}

/// `createSessionRecency` (packages/app/src/runtime/server/data.ts:95-98,139-188).
/// After catch-up, keep the server's time as a floor for a stale page.
#[derive(Clone, Copy)]
enum SendTime {
    Accepted { sent_at: i64, server_updated_at: i64 },
    CaughtUp(i64),
}

impl Page {
    fn listed(&mut self, list: &[SessionInfo]) {
        self.entries.clear();
        if self.entries.capacity() > list.len().saturating_mul(2).saturating_add(64) {
            self.entries.shrink_to(list.len());
        }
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
pub enum Reload { #[default] BeforeFirstPage, Idle, Scheduled(Instant) }
enum Event { Invalidate, Poll, Refresh, Listed }
enum Effect { None, Wake(Duration), Fetch }

impl Reload {
    fn step(&mut self, event: Event, now: Instant) -> Effect {
        match event {
            Event::Invalidate | Event::Refresh if matches!(self, Self::BeforeFirstPage) => (),
            Event::Listed if matches!(self, Self::BeforeFirstPage) => *self = Self::Idle,
            Event::Listed => (),
            Event::Invalidate => *self = Self::Scheduled(now + Duration::from_millis(250)),
            Event::Refresh => *self = Self::Idle,
            Event::Poll => match *self {
                Self::BeforeFirstPage | Self::Idle => (),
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

/// Maximum descendant depth protected beneath an active family root (matches
/// `shell/memory_reclaim/keep.rs` and `session_cost`).
const MAX_FAMILY_DEPTH: usize = 32;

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
        if let Source::Live { requests: Some(r), .. } = &*self.source {
            for id in verify { r.send(Request::Lookup(id)).ok(); }
        }
        self.sidebar_inbox.heard_sessions();
        self.note_tab_titles();
    }

    /// Bounds monotonic `ServerData::sessions` growth across long multi-server runs by trimming
    /// unreferenced stale rows (completed subagents first, then aged archived roots beyond
    /// `ARCHIVED_LIMIT`, while keeping an independent [`MAX_RETAINED_ROOTS`] active-root budget)
    /// whenever `list.len()` exceeds [`MAX_RETAINED_SESSIONS`]. Skips trimming during the brief
    /// multi-window startup gap while a sibling window has not yet reported its shown tabs/route.
    fn prune_stale_sessions(
        &self,
        here: &opencode_kit::servers::ServerKey,
        incoming_len: usize,
        verify: &[String],
        list: &mut Vec<SessionInfo>,
    ) {
        let len = list.len();
        if len <= MAX_RETAINED_SESSIONS || crate::windows::any_other_window_unreported(&self.window.id) {
            return;
        }
        let other_shown = crate::windows::other_windows_shown(&self.window.id, here);
        let has_manual_unread = self
            .kernel
            .slots
            .try_untracked(&crate::session_menu::MENUS)
            .is_some_and(|m| m.unread_generation() != 0);
        let keep = {
            let mut id_to_idx: HashMap<&str, usize> = HashMap::with_capacity(len);
            for (i, s) in list.iter().enumerate() {
                id_to_idx.entry(s.id.as_str()).or_insert(i);
            }
            let parent_idx: Vec<Option<usize>> = list
                .iter()
                .map(|s| s.parent.as_deref().and_then(|p| id_to_idx.get(p).copied()))
                .collect();
            let mut protected = vec![false; len];
            let mut family_seeds = vec![false; len];
            protected[..incoming_len.min(len)].fill(true);
            let mark = |id: &str, keep_family: bool, prot: &mut [bool], seeds: &mut [bool]| {
                if let Some(&idx) = id_to_idx.get(id) {
                    prot[idx] = true;
                    if keep_family {
                        seeds[idx] = true;
                    }
                }
            };
            for tab in &*self.tabs {
                if !tab.is_draft() && tab.server == *here {
                    mark(&tab.id, true, &mut protected, &mut family_seeds);
                }
            }
            if let Some(pins) = self.kernel.slots.try_untracked(&crate::tabs::pins::PINS) {
                for r in pins.doc.refs() {
                    if r.server == *here {
                        mark(&r.session_id, false, &mut protected, &mut family_seeds);
                    }
                }
            }
            if let Some(nav) = self.kernel.slots.try_untracked(&crate::shell::navigation::NEW_NAV) {
                for key in nav.groups.doc.membership.keys() {
                    if let Some((srv, id)) = key.split_once('\0')
                        && srv == here.as_str()
                    {
                        mark(id, false, &mut protected, &mut family_seeds);
                    }
                }
            }
            for key in &self.project_state.recent.pins {
                if let Some((srv, id)) = key.split_once('\0')
                    && srv == here.as_str()
                {
                    mark(id, false, &mut protected, &mut family_seeds);
                }
            }
            for id in &other_shown {
                mark(id, true, &mut protected, &mut family_seeds);
            }
            if let crate::Route::Session { id, server } = &*self.route
                && server == here
            {
                mark(id, true, &mut protected, &mut family_seeds);
            }
            if let Some(opening) = self.opening.as_ref() {
                mark(&opening.id, true, &mut protected, &mut family_seeds);
                if let crate::Route::Session { id, server } = &opening.from
                    && server == here
                {
                    mark(id, true, &mut protected, &mut family_seeds);
                }
            }
            for id in &*self.running {
                mark(id, false, &mut protected, &mut family_seeds);
            }
            for p in &*self.pending {
                mark(p.session(), false, &mut protected, &mut family_seeds);
            }
            for (sid, _) in &*self.requests {
                mark(sid, false, &mut protected, &mut family_seeds);
            }
            for (sid, inbox) in &*self.inboxes {
                if !inbox.items.is_empty() || inbox.compaction.is_some() {
                    mark(sid, false, &mut protected, &mut family_seeds);
                }
            }
            for sid in self.unsent.session_ids() {
                mark(sid, false, &mut protected, &mut family_seeds);
            }
            for id in verify {
                mark(id, false, &mut protected, &mut family_seeds);
            }
            for sid in self.transcripts.keys() {
                mark(sid, true, &mut protected, &mut family_seeds);
            }
            if let Some(shells) = self.kernel.slots.try_untracked(&crate::subagents::SHELLS) {
                for sh in shells.running() {
                    mark(&sh.session, false, &mut protected, &mut family_seeds);
                }
                match &shells.activity.panel {
                    crate::subagents::activity::Panel::Shell { shell, .. } => mark(&shell.session, true, &mut protected, &mut family_seeds),
                    crate::subagents::activity::Panel::Script { script, .. } => mark(&script.session, true, &mut protected, &mut family_seeds),
                    _ => {}
                }
                for key in shells.activity.stopping.keys() {
                    mark(key, false, &mut protected, &mut family_seeds);
                }
                let scope = if self.live() { here.as_str() } else { "" };
                if let Some(tracker) = shells.jobs.get(scope) {
                    for job in tracker.running() {
                        mark(job.owner(), false, &mut protected, &mut family_seeds);
                        mark(&job.session_id, false, &mut protected, &mut family_seeds);
                    }
                }
            }
            for (i, s) in list.iter().enumerate() {
                if !protected[i]
                    && (self.stops.has(&s.id)
                        || self.queue.starts.has(&s.id)
                        || (s.parent.is_none()
                            && ((!s.is_archived() && s.unread())
                                || (has_manual_unread
                                    && crate::session_menu::unread::manual(self, here, &s.id)))))
                {
                    protected[i] = true;
                }
            }
            let arch_limit = crate::inbox_model::ARCHIVED_LIMIT;
            for a in self.inbox_archived().iter().take(arch_limit) {
                mark(&a.id, false, &mut protected, &mut family_seeds);
            }
            let mut archived_roots: Vec<usize> = (0..len)
                .filter(|&i| list[i].parent.is_none() && list[i].is_archived())
                .collect();
            if archived_roots.len() > arch_limit {
                archived_roots.select_nth_unstable_by_key(arch_limit, |&i| {
                    let s = &list[i];
                    (std::cmp::Reverse(s.archived().unwrap_or(0)), std::cmp::Reverse(s.active_ms()), i)
                });
                archived_roots.truncate(arch_limit);
            }
            for i in archived_roots {
                protected[i] = true;
            }
            // Resolve each family seed (open tab, shown route, opening session, sibling window,
            // resident transcript, open shell panel) up to its topmost loaded ancestor (cycle-safe,
            // O(N)) and protect all loaded descendants up to `MAX_FAMILY_DEPTH` (32) so
            // `session_cost`, browser RPC subagent retention, and Inbox sibling subagents stay exact.
            let mut family_roots = vec![false; len];
            let mut walked = vec![false; len];
            for start in 0..len {
                if !family_seeds[start] {
                    continue;
                }
                family_roots[start] = true;
                let mut cur = start;
                while let Some(p) = parent_idx[cur] {
                    if walked[cur] {
                        break;
                    }
                    walked[cur] = true;
                    cur = p;
                }
                family_roots[cur] = true;
            }
            for i in 0..len {
                if protected[i] {
                    continue;
                }
                let mut cur = i;
                for _ in 0..=MAX_FAMILY_DEPTH {
                    if family_roots[cur] {
                        protected[i] = true;
                        break;
                    }
                    let Some(p) = parent_idx[cur] else { break };
                    cur = p;
                }
            }
            mark_ancestors(&parent_idx, &mut protected);
            // Honor expanded Recent "Show more" rows in the sidebar's exact sort order.
            if self.project_state.recent.revealed > 0 {
                let recent_visible =
                    crate::view::sidebar::recent::VISIBLE.saturating_add(self.project_state.recent.revealed);
                let mut active_roots: Vec<usize> = (0..len)
                    .filter(|&i| list[i].parent.is_none() && !list[i].is_archived())
                    .collect();
                if active_roots.len() > recent_visible {
                    active_roots.select_nth_unstable_by_key(recent_visible, |&i| {
                        let s = &list[i];
                        (std::cmp::Reverse(self.recent_page.time(s)), s.id.as_str(), i)
                    });
                    active_roots.truncate(recent_visible);
                }
                for i in active_roots {
                    protected[i] = true;
                }
            }
            // Separate unarchived-root budget so large protected subagent trees cannot starve older
            // active roots out of memory.
            let protected_active_roots = (0..len)
                .filter(|&i| protected[i] && list[i].parent.is_none() && !list[i].is_archived())
                .count();
            let root_budget = MAX_RETAINED_ROOTS.saturating_sub(protected_active_roots);
            if root_budget > 0 {
                let mut extra_roots: Vec<usize> = (0..len)
                    .filter(|&i| !protected[i] && list[i].parent.is_none() && !list[i].is_archived())
                    .collect();
                if extra_roots.len() > root_budget {
                    extra_roots.select_nth_unstable_by_key(root_budget, |&i| {
                        let s = &list[i];
                        (std::cmp::Reverse(self.recent_page.time(s)), s.id.as_str(), i)
                    });
                    extra_roots.truncate(root_budget);
                }
                for i in extra_roots {
                    protected[i] = true;
                }
            }
            // Fill any remaining capacity up to `MAX_RETAINED_SESSIONS` with archived roots beyond
            // `ARCHIVED_LIMIT` (tier 1) before unreferenced completed subagents (tier 2).
            let protected_count = protected.iter().filter(|&&k| k).count();
            let extra_budget = MAX_RETAINED_SESSIONS.saturating_sub(protected_count);
            if extra_budget > 0 {
                let mut unprotected: Vec<usize> = (0..len)
                    .filter(|&i| !protected[i] && (list[i].parent.is_some() || list[i].is_archived()))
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
            protected
        };
        let mut i = 0usize;
        list.retain(|_| {
            let k = keep[i];
            i += 1;
            k
        });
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
        match self.recent_reload.step(Event::Poll, now) {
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
                if let Source::Live { requests: Some(r), .. } = &*self.source { r.send(Request::Sessions).ok(); }
            }
            Effect::None => {
                let win = self.window.id.as_str();
                ARMED_RELOAD.with(|v| { let mut e = v.borrow_mut(); if !e.is_empty() { e.retain(|(id, tok, _, _)| !(id == win && *tok == token)); } });
            }
        }
    }
}
