//! Recent ranks the shared session records by the last list response. Projects and Customize
//! use the records' live server times (`shell/titlebar/recent-sessions-model.ts:397-417`,
//! `sidebar-organized.tsx:238-251`, `sidebar-customized.tsx:190-275`).

mod page;
mod prune;

use std::collections::{HashMap, HashSet};
use std::hash::{Hash, Hasher};
use std::time::Duration;
use rune::time::Instant;
use opencode_kit::client::Request;
use opencode_kit::model::{OptTimestamp, SessionInfo, SharedStr};
use serde_json::Value;
use crate::{App, Source};

pub use page::Page;
use page::CleanReclaimStamp;
pub(crate) use prune::{SHRINK_HEADROOM, has_ancestor_in, shrink_sessions_vec};
use prune::{
    MAX_UNREAD_ROOT_PINS, PARKED_NO_TAB_MAX_ROOTS, PrunePolicy, PruneRequest, ReclaimMode,
    mark_ancestors, mark_family, needs_sessions_shrink,
};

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

impl App {
    /// Replace the page, dropping active roots that vanished from it (archived or deleted while
    /// disconnected) unless open in a tab or active route, which are re-verified via `Lookup`,
    /// then pruning excess stale unreferenced rows above `MAX_RETAINED_SESSIONS`.
    pub(crate) fn sessions_listed(&mut self, mut list: Vec<SessionInfo>) {
        let prev_listed: HashSet<SharedStr> = self.recent_page.entries.keys().cloned().collect();
        let incoming_len = list.len();
        let complete = incoming_len < opencode_kit::client::SESSION_INDEX_LIMIT;
        let viewed: HashMap<SharedStr, OptTimestamp> = self.sessions.iter().map(|s| (s.id.clone(), s.viewed)).collect();
        for info in &mut list {
            if let Some((existing_id, &old)) = viewed.get_key_value(info.id.as_str()) {
                info.id = existing_id.clone();
                info.viewed = info.viewed.max(old);
            }
        }
        self.recent_page.listed(&list);
        let new_oldest = self.recent_page.range.map(|(min, _)| min);
        self.recent_reload.step(Event::Listed, Instant::now());
        let here = crate::servers::runtime::active(self).clone();
        let track_evicted = rune::Tracked::untracked(&self.recent_page).has_sends_or_receipts();
        let mut evicted: HashSet<SharedStr> = HashSet::new();
        let mut verify = Vec::new();
        for old in self.sessions.drain(..) {
            if self.recent_page.entries.contains_key(old.id.as_str()) { continue; }
            let vanished = old.parent.is_none()
                && !old.is_archived()
                && prev_listed.contains(old.id.as_str())
                && (complete || new_oldest.is_some_and(|oldest| old.active_ms() >= oldest));
            if vanished {
                let open = self.tabs.iter().any(|t| !t.is_draft() && crate::servers::runtime::same_peer_key(&t.server, &here) && t.id == old.id)
                    || matches!(&*self.route, crate::Route::Session { id, server } if crate::servers::runtime::same_peer_key(server, &here) && *id == old.id);
                if !open {
                    if track_evicted {
                        evicted.insert(old.id.clone());
                    }
                    continue;
                }
                verify.push(old.id.to_string());
            }
            list.push(old);
        }
        let parked_zero_tab = self.is_parked_zero_tab_server(&here, false);
        let policy = if parked_zero_tab {
            PrunePolicy::for_reclaim(ReclaimMode::ParkedZeroTab)
        } else {
            PrunePolicy::listed()
        };
        let keep_incoming = if parked_zero_tab {
            incoming_len.min(PARKED_NO_TAB_MAX_ROOTS)
        } else {
            incoming_len
        };
        let req = PruneRequest { here: &here, incoming_len, keep_incoming, verify: &verify, policy };
        let evicted_root = self.prune_stale_sessions(req, &mut list, &mut evicted, track_evicted);
        shrink_sessions_vec(&mut list, parked_zero_tab);
        *self.sessions = list;
        if parked_zero_tab {
            let dropped_recent = self.prune_recent_page_entries(&evicted);
            if evicted_root || dropped_recent {
                self.recent_reload.step(Event::Truncate, Instant::now());
            }
        } else {
            let (prune_sends, prune_receipts) =
                rune::Tracked::untracked(&self.recent_page).has_evicted_sends(&evicted);
            if prune_sends || prune_receipts {
                self.recent_page.prune_evicted_sends(&evicted, prune_sends, prune_receipts);
            }
        }
        if let Source::Live { requests: Some(r), .. } = &*self.source {
            for id in verify { r.send(Request::Lookup(id)).ok(); }
        }
        self.note_tab_titles();
    }

    /// Prunes unreferenced stale rows in the currently checked-out `ServerData::sessions` during
    /// `memory_reclaim` (`Maintenance` / `FullRest`) and tab close without bumping tracked cells
    /// when nothing is evicted. Caps 0-tab parked servers at `250` root sessions while preserving
    /// 100% of open tabs, their subagent trees, pins, running sessions, and archived-peek rows.
    fn clean_reclaim_stamp(&self, here: &opencode_kit::servers::ServerKey, win_id: &str, mode: ReclaimMode) -> CleanReclaimStamp {
        let mut h = rustc_hash::FxHasher::default();
        let cv = |id: u64, ver: u64| (id, ver);
        (
            here.as_str(), mode, self.live(), crate::shell::navigation::subagents::enabled(self),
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

    fn shrink_sessions_preserving_lineage(&mut self, parked_zero_tab: bool) -> bool {
        let list = rune::Tracked::untracked(&self.sessions);
        if !needs_sessions_shrink(list.len(), list.capacity(), parked_zero_tab) {
            return false;
        }
        let id = rune::Tracked::id(&self.sessions);
        let before = rune::Tracked::version(&self.sessions);
        let shrunk = shrink_sessions_vec(&mut self.sessions, parked_zero_tab);
        if shrunk {
            let after = rune::Tracked::version(&self.sessions);
            crate::session_cost::record_non_cost_lineage_bump(self, id, before, after);
        }
        shrunk
    }

    pub(crate) fn prune_sessions_on_reclaim(&mut self, parked_zero_tab: bool) -> bool {
        let mode = if parked_zero_tab { ReclaimMode::ParkedZeroTab } else { ReclaimMode::Maintenance };
        self.prune_sessions_with_mode(mode)
    }

    /// Returns `true` when `here` is a live background server with zero open tabs (including
    /// drafts), zero active route, zero in-flight opening transition, and zero live sibling-window
    /// views (session tabs, drafts, active route, Home, or Settings) — and all sibling windows
    /// have reported their state. Shared by `sessions_listed`, `sweep_current_server`, and
    /// `on_tab_closed` so every reclaim path agrees.
    pub(crate) fn is_parked_zero_tab_server(
        &self,
        here: &opencode_kit::servers::ServerKey,
        is_foreground: bool,
    ) -> bool {
        if !self.live() || is_foreground {
            return false;
        }
        let desired = crate::servers::runtime::desired(self);
        if crate::servers::runtime::same_peer_key(here, &desired) {
            return false;
        }
        let win_id = &rune::Tracked::untracked(&self.window).id;
        if crate::windows::any_other_window_unreported(win_id) {
            return false;
        }
        let same_srv = |srv: &opencode_kit::servers::ServerKey| {
            crate::servers::runtime::same_peer_key(srv, here)
        };
        let any_tab_here = rune::Tracked::untracked(&self.tabs).iter().any(|t| same_srv(&t.server));
        let route_here = matches!(
            rune::Tracked::untracked(&self.route),
            crate::Route::Session { server, .. } if same_srv(server)
        );
        let opening_here = rune::Tracked::untracked(&self.opening).is_some();
        !any_tab_here
            && !route_here
            && !opening_here
            && !crate::windows::other_windows_use_server(win_id, here)
    }

    /// 30 s active-sweep maintenance: trims `Vec<SessionInfo>` doubling slack and caps runaway
    /// growth above `MAX_RETAINED_SESSIONS` using `PrunePolicy::listed()` on active/tabbed
    /// servers, while immediately applying `ReclaimMode::ParkedZeroTab` (`250` roots +
    /// orphan-subagent prune) on 0-tab parked servers.
    pub(crate) fn trim_sessions_on_active_sweep(&mut self, parked_zero_tab: bool) -> bool {
        let mode = if parked_zero_tab { ReclaimMode::ParkedZeroTab } else { ReclaimMode::Active };
        self.prune_sessions_with_mode(mode)
    }

    fn prune_sessions_with_mode(&mut self, mode: ReclaimMode) -> bool {
        let parked_zero_tab = mode == ReclaimMode::ParkedZeroTab;
        let here = crate::servers::runtime::active(self).clone();
        let win_id = rune::Tracked::untracked(&self.window).id.clone();
        if crate::windows::any_other_window_unreported(&win_id) { return false; }
        let stamp = self.clean_reclaim_stamp(&here, &win_id, mode);
        let needs_shrink = {
            let list = rune::Tracked::untracked(&self.sessions);
            needs_sessions_shrink(list.len(), list.capacity(), parked_zero_tab)
        };
        if !needs_shrink && rune::Tracked::untracked(&self.recent_page).clean_reclaim.get() == Some(stamp) {
            return false;
        }
        let policy = PrunePolicy::for_reclaim(mode);
        let plan = {
            let list = rune::Tracked::untracked(&self.sessions);
            let req = PruneRequest {
                here: &here,
                incoming_len: 0,
                keep_incoming: 0,
                verify: &[],
                policy,
            };
            self.compute_session_keep_mask(req, list).and_then(|keep| {
                if keep.iter().all(|&k| k) { return None; }
                let evicted_root = list.iter().enumerate().any(|(i, s)| !keep[i] && s.parent.is_none() && !s.is_archived());
                Some((keep, evicted_root))
            })
        };
        let Some((keep, evicted_root)) = plan else {
            let shrunk = self.shrink_sessions_preserving_lineage(parked_zero_tab);
            let after = if shrunk { self.clean_reclaim_stamp(&here, &win_id, mode) } else { stamp };
            rune::Tracked::untracked(&self.recent_page).clean_reclaim.set(Some(after));
            return shrunk;
        };
        let track_evicted = rune::Tracked::untracked(&self.recent_page).has_sends_or_receipts();
        let mut evicted: HashSet<SharedStr> = HashSet::new();
        let mut i = 0usize;
        self.sessions.retain(|s| {
            let k = keep[i];
            i += 1;
            if !k && track_evicted { evicted.insert(s.id.clone()); }
            k
        });
        shrink_sessions_vec(&mut self.sessions, parked_zero_tab);
        let dropped_recent = self.prune_recent_page_entries(&evicted);
        if parked_zero_tab && (evicted_root || dropped_recent) {
            self.recent_reload.step(Event::Truncate, Instant::now());
        }
        self.session_search.invalidate();
        let after = self.clean_reclaim_stamp(&here, &win_id, mode);
        rune::Tracked::untracked(&self.recent_page).clean_reclaim.set(Some(after));
        true
    }

    /// Drops dead session IDs from `recent_page.entries` and explicitly evicted session IDs from
    /// `recent_page.{sends, receipts}` while keeping `range` intact, skipping any mutation to
    /// `Tracked<Page>` when nothing needs pruning.
    fn prune_recent_page_entries(&mut self, evicted: &HashSet<SharedStr>) -> bool {
        let (prune_entries, prune_sends, prune_receipts) = {
            let page = rune::Tracked::untracked(&self.recent_page);
            let prune_entries = !page.entries.is_empty() && {
                let live: HashSet<&str> = rune::Tracked::untracked(&self.sessions)
                    .iter()
                    .map(|s| s.id.as_str())
                    .collect();
                page.entries.keys().any(|id| !live.contains(id.as_str()))
            };
            let (prune_sends, prune_receipts) = page.has_evicted_sends(evicted);
            (prune_entries, prune_sends, prune_receipts)
        };
        if !prune_entries && !prune_sends && !prune_receipts {
            return false;
        }
        let live: HashSet<SharedStr> = if prune_entries {
            rune::Tracked::untracked(&self.sessions)
                .iter()
                .map(|s| s.id.clone())
                .collect()
        } else {
            HashSet::new()
        };
        let page = &mut *self.recent_page;
        if prune_entries {
            page.prune_dead_entries(&live);
        }
        page.prune_evicted_sends(evicted, prune_sends, prune_receipts);
        prune_entries
    }

    /// Bounds monotonic `ServerData::sessions` growth across long multi-server runs by trimming
    /// unreferenced stale rows (completed subagents first, then aged archived roots beyond
    /// `ARCHIVED_LIMIT`, while keeping an independent [`MAX_RETAINED_ROOTS`] active-root budget)
    /// whenever `list.len()` exceeds `MAX_RETAINED_SESSIONS`. Skips trimming during the brief
    /// multi-window startup gap while a sibling window has not yet reported its shown tabs/route.
    fn prune_stale_sessions(
        &self,
        req: PruneRequest<'_>,
        list: &mut Vec<SessionInfo>,
        evicted: &mut HashSet<SharedStr>,
        track_evicted: bool,
    ) -> bool {
        let Some(keep) = self.compute_session_keep_mask(req, list) else {
            return false;
        };
        let mut evicted_root = false;
        let mut i = 0usize;
        list.retain(|s| {
            let k = keep[i];
            i += 1;
            if !k {
                evicted_root |= s.parent.is_none() && !s.is_archived();
                if track_evicted {
                    evicted.insert(s.id.clone());
                }
            }
            k
        });
        evicted_root
    }

    fn compute_session_keep_mask(
        &self,
        req: PruneRequest<'_>,
        list: &[SessionInfo],
    ) -> Option<Vec<bool>> {
        let PruneRequest { here, incoming_len, keep_incoming, verify, policy } = req;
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
        let incoming_end = incoming_len.min(len);
        if keep_incoming >= incoming_end {
            protected[..incoming_end].fill(true);
        } else if keep_incoming > 0 {
            let mut incoming_roots: Vec<usize> = (0..incoming_end)
                .filter(|&i| list[i].parent.is_none() && !list[i].is_archived())
                .collect();
            if incoming_roots.len() > keep_incoming {
                incoming_roots.select_nth_unstable_by_key(keep_incoming, |&i| {
                    (std::cmp::Reverse(recent_page.time(&list[i])), list[i].id.as_str(), i)
                });
                incoming_roots.truncate(keep_incoming);
            }
            for i in incoming_roots {
                protected[i] = true;
            }
        }
        let pins = self.kernel.slots.try_untracked(&crate::tabs::pins::PINS);
        let nav = self.kernel.slots.try_untracked(&crate::shell::navigation::NEW_NAV);
        let shells = self.kernel.slots.try_untracked(&crate::subagents::SHELLS);
        let mark_one = |id: &str, prot: &mut [bool]| { if let Some(&idx) = id_to_idx.get(id) { prot[idx] = true; } };
        let same_srv = |srv: &opencode_kit::servers::ServerKey| crate::servers::runtime::same_peer_key(srv, here);
        let same_srv_str = |srv: &str| {
            if srv == here.as_str() { return true; }
            #[cfg(target_arch = "wasm32")]
            { same_srv(&opencode_kit::servers::ServerKey::new(srv)) }
            #[cfg(not(target_arch = "wasm32"))]
            { false }
        };
        for tab in tabs {
            if !tab.is_draft() && same_srv(&tab.server) { mark_family(&tab.id, &id_to_idx, &mut protected, &mut family_seeds, &mut family_seed_ids); }
        }
        if let Some(pins) = pins {
            for r in pins.doc.refs() {
                if same_srv(&r.server) { mark_family(&r.session_id, &id_to_idx, &mut protected, &mut family_seeds, &mut family_seed_ids); }
            }
        }
        if let Some(nav) = nav {
            for key in nav.groups.doc.membership.keys() {
                if let Some((srv, id)) = key.split_once('\0') && same_srv_str(srv) { mark_one(id, &mut protected); }
            }
        }
        for key in &self.project_state.recent.pins {
            if let Some((srv, id)) = key.split_once('\0') && same_srv_str(srv) { mark_family(id, &id_to_idx, &mut protected, &mut family_seeds, &mut family_seed_ids); }
        }
        for id in &other_shown { mark_family(id, &id_to_idx, &mut protected, &mut family_seeds, &mut family_seed_ids); }
        if let crate::Route::Session { id, server } = route && same_srv(server) {
            mark_family(id, &id_to_idx, &mut protected, &mut family_seeds, &mut family_seed_ids);
        }
        if let Some(opening) = opening.as_ref() {
            mark_family(&opening.id, &id_to_idx, &mut protected, &mut family_seeds, &mut family_seed_ids);
            if let crate::Route::Session { id, server } = &opening.from && same_srv(server) {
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
        // Always preserve the newest `policy.max_roots` unarchived roots independently of pins,
        // running sessions, pending requests, or unread backlogs so protected older roots can
        // never evict fresh roots within the retention window (`250` on 0-tab parked servers).
        let mut newest_roots: Vec<usize> = (0..len)
            .filter(|&i| list[i].parent.is_none() && !list[i].is_archived())
            .collect();
        if newest_roots.len() > policy.max_roots {
            newest_roots.select_nth_unstable_by_key(policy.max_roots, |&i| {
                (std::cmp::Reverse(recent_page.time(&list[i])), list[i].id.as_str(), i)
            });
            newest_roots.truncate(policy.max_roots);
        }
        for i in newest_roots {
            protected[i] = true;
        }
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
