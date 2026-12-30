//! Desktop `App` adapter over [`opencode_runtime::recent_page`].
//!
//! Recent ranks the shared session records by the last list response. Projects and Customize
//! use the records' live server times (`shell/titlebar/recent-sessions-model.ts:397-417`,
//! `sidebar-organized.tsx:238-251`, `sidebar-customized.tsx:190-275`).

use std::cell::RefCell;
use std::hash::{Hash, Hasher};

use opencode_kit::client::Request;
use opencode_kit::model::SessionInfo;
use opencode_kit::servers::ServerKey;
pub use opencode_runtime::recent_page::{Page, Reload};
pub(crate) use opencode_runtime::recent_page::{has_ancestor_in, reloads_on};
use opencode_runtime::recent_page::{
    ArmedReloads, CleanReclaimStamp, Effect, Event, KeepMaskBuilder, PrunePolicy, ReclaimMode,
    apply_keep_mask, commit_reclaim_prune, finish_listed_page, listed_policy,
    needs_sessions_shrink, prepare_listed, shrink_sessions_vec, unordered_id_sig,
};
use rune::Tracked;
use rune::time::Instant;

use crate::{App, Source};

/// Minimum discarded session count before offloading drops to the shared `bg-drop` worker so tiny
/// list refreshes avoid queuing overhead.
const DROP_OFF_UI_MIN_SESSIONS: usize = 64;
/// Backing-buffer capacity floor (`512 * 144 B = 72 KiB`) for offloading an empty-after-merge old
/// `sessions` vector whose rows were all retained into the replacement list.
const DROP_OFF_UI_MIN_CAPACITY: usize = 512;
/// Unique even ASCII `WakeKey` (`b"rec_rld0"`, LSB `0`) for per-window trailing-edge recent-page
/// reload wakes across active and parked servers.
const RECENT_RELOAD_WAKE_KEY: rune::WakeKey = rune::WakeKey::new(0x7265_635f_726c_6430);

/// Per-window earliest-deadline tracker so polling one server never overwrites or cancels
/// another server's earlier `Reload::Scheduled` wake under `RECENT_RELOAD_WAKE_KEY`.
#[derive(Default)]
struct RecentReloadWake {
    pending: Vec<(ServerKey, Instant)>,
    armed: Option<Instant>,
}

static RECENT_RELOAD_WAKE: opencode_kernel::Slot<RecentReloadWake> =
    opencode_kernel::Slot::new_untracked_mut();

fn reconcile_recent_reload_wake(
    state: &mut RecentReloadWake,
    now: Instant,
    force_arm: bool,
    tx: &mut rune::Tx,
) {
    match state.pending.iter().map(|(_, at)| *at).min() {
        Some(at) if force_arm || state.armed != Some(at) => {
            state.armed = Some(at);
            tx.wake_after_key(RECENT_RELOAD_WAKE_KEY, at.saturating_duration_since(now));
        }
        Some(_) => {}
        None => {
            if state.armed.take().is_some() {
                tx.cancel_wake(RECENT_RELOAD_WAKE_KEY);
            }
        }
    }
}

impl App {
    /// Replace the page, dropping active roots that vanished from it (archived or deleted while
    /// disconnected) unless open in a tab or active route, which are re-verified via `Lookup`,
    /// then pruning excess stale unreferenced rows above `MAX_RETAINED_SESSIONS`.
    pub(crate) fn sessions_listed(&mut self, mut list: Vec<SessionInfo>) {
        let now = Instant::now();
        let here = crate::servers::runtime::active(self).clone();
        let tabs = &self.tabs;
        let route = &self.route;
        let mut prep = prepare_listed(
            &mut self.sessions,
            &mut self.recent_page,
            &mut self.recent_reload,
            &mut list,
            now,
            |sid| {
                tabs.iter().any(|t| {
                    !t.is_draft()
                        && crate::servers::runtime::same_peer_key(&t.server, &here)
                        && t.id.as_str() == sid
                }) || matches!(
                    &**route,
                    crate::Route::Session { id, server }
                        if crate::servers::runtime::same_peer_key(server, &here)
                            && id.as_str() == sid
                )
            },
        );
        let parked_zero_tab = self.is_parked_zero_tab_server(&here, false);
        let (policy, keep_incoming) = listed_policy(prep.incoming_len, parked_zero_tab);
        let evicted_root = self
            .compute_session_keep_mask(
                &here,
                (prep.incoming_len, keep_incoming),
                &prep.verify,
                policy,
                &list,
            )
            .is_some_and(|keep| {
                apply_keep_mask(
                    &mut list,
                    &keep,
                    &mut prep.evicted,
                    prep.track_evicted,
                    Some(&mut prep.discarded),
                )
            });
        shrink_sessions_vec(&mut list, parked_zero_tab);
        // `prepare_listed` already moved the old backing buffer out via `std::mem::take`, so this
        // replaces an empty `Vec::new()` without freeing on the UI thread.
        *self.sessions = list;
        finish_listed_page(
            &mut self.recent_page,
            &mut self.recent_reload,
            &self.sessions,
            &prep.evicted,
            parked_zero_tab.then_some(evicted_root),
            now,
        );
        if prep.discarded.len() >= DROP_OFF_UI_MIN_SESSIONS
            || prep.discarded.capacity() >= DROP_OFF_UI_MIN_CAPACITY
        {
            opencode_ui::drop_off_ui((prep.discarded, prep.evicted));
        }
        if let Source::Live { requests: Some(r), .. } = &*self.source {
            for id in prep.verify {
                r.send(Request::Lookup(id)).ok();
            }
        }
        self.note_tab_titles();
    }

    fn clean_reclaim_stamp(
        &self,
        here: &ServerKey,
        win_id: &str,
        mode: ReclaimMode,
    ) -> CleanReclaimStamp {
        let mut h = rustc_hash::FxHasher::default();
        let cv = |id: u64, ver: u64| (id, ver);
        (
            here.as_str(),
            mode,
            self.live(),
            crate::shell::navigation::subagents::enabled(self),
            cv(Tracked::id(&self.route), Tracked::version(&self.route)),
            cv(Tracked::id(&self.opening), Tracked::version(&self.opening)),
            cv(Tracked::id(&self.running), Tracked::version(&self.running)),
            cv(Tracked::id(&self.pending), Tracked::version(&self.pending)),
            cv(Tracked::id(&self.requests), Tracked::version(&self.requests)),
        )
            .hash(&mut h);
        (
            cv(Tracked::id(&self.inboxes), Tracked::version(&self.inboxes)),
            cv(Tracked::id(&self.unsent), Tracked::version(&self.unsent)),
            cv(Tracked::id(&self.stops), Tracked::version(&self.stops)),
            cv(Tracked::id(&self.queue.starts), Tracked::version(&self.queue.starts)),
            cv(Tracked::id(&self.recent_page), Tracked::version(&self.recent_page)),
        )
            .hash(&mut h);
        (
            (
                self.kernel.slots.cell_id(&crate::tabs::pins::PINS),
                self.kernel.slots.version(&crate::tabs::pins::PINS),
            ),
            (
                self.kernel.slots.cell_id(&crate::shell::navigation::NEW_NAV),
                self.kernel.slots.version(&crate::shell::navigation::NEW_NAV),
            ),
            (
                self.kernel.slots.cell_id(&crate::subagents::SHELLS),
                self.kernel.slots.version(&crate::subagents::SHELLS),
            ),
            (
                self.kernel.slots.cell_id(&crate::session_menu::MENUS),
                self.kernel
                    .slots
                    .try_untracked(&crate::session_menu::MENUS)
                    .map_or(0, |m| m.unread_generation()),
            ),
            crate::session_menu::unread::current_generation(),
        )
            .hash(&mut h);
        let transcripts = Tracked::untracked(&self.transcripts);
        let tr_sig = unordered_id_sig(transcripts.keys().map(String::as_str));
        let arch = self.inbox_archived();
        let arch_sig = unordered_id_sig(
            arch.iter().take(crate::inbox_model::ARCHIVED_LIMIT).map(|s| s.id.as_str()),
        );
        let mut other_shown = crate::windows::other_windows_shown(win_id, here);
        crate::view::splits::keep(self, here, &mut other_shown);
        let other_sig = unordered_id_sig(other_shown.iter().map(String::as_str));
        (transcripts.len(), tr_sig, arch.len(), arch_sig, other_shown.len(), other_sig)
            .hash(&mut h);
        CleanReclaimStamp {
            sessions_structural: crate::session_cost::sessions_structural_version(self),
            tabs_version: cv(Tracked::id(&self.tabs), Tracked::version(&self.tabs)),
            kept_set_digest: h.finish(),
        }
    }

    fn shrink_sessions_preserving_lineage(&mut self, parked_zero_tab: bool) -> bool {
        let list = Tracked::untracked(&self.sessions);
        if !needs_sessions_shrink(list.len(), list.capacity(), parked_zero_tab) {
            return false;
        }
        let id = Tracked::id(&self.sessions);
        let before = Tracked::version(&self.sessions);
        let shrunk = shrink_sessions_vec(&mut self.sessions, parked_zero_tab);
        if shrunk {
            let after = Tracked::version(&self.sessions);
            crate::session_cost::record_non_cost_lineage_bump(self, id, before, after);
        }
        shrunk
    }

    /// Prunes unreferenced stale rows in the currently checked-out `ServerData::sessions` during
    /// `memory_reclaim` (`Maintenance` / `FullRest`) and tab close without bumping tracked cells
    /// when nothing is evicted. Caps 0-tab parked servers at `250` root sessions while preserving
    /// 100% of open tabs, their subagent trees, pins, running sessions, and archived-peek rows.
    pub(crate) fn prune_sessions_on_reclaim(&mut self, parked_zero_tab: bool) -> bool {
        let mode = if parked_zero_tab {
            ReclaimMode::ParkedZeroTab
        } else {
            ReclaimMode::Maintenance
        };
        self.prune_sessions_with_mode(mode)
    }

    /// Returns `true` when `here` is a live background server with zero open tabs (including
    /// drafts), zero active route, zero in-flight opening transition, and zero live sibling-window
    /// views (session tabs, drafts, active route, Home, or Settings) — and all sibling windows
    /// have reported their state. Shared by `sessions_listed`, `sweep_current_server`, and
    /// `on_tab_closed` so every reclaim path agrees.
    pub(crate) fn is_parked_zero_tab_server(&self, here: &ServerKey, is_foreground: bool) -> bool {
        if !self.live() || is_foreground {
            return false;
        }
        let desired = crate::servers::runtime::desired(self);
        if crate::servers::runtime::same_peer_key(here, &desired) {
            return false;
        }
        let win_id = &Tracked::untracked(&self.window).id;
        if crate::windows::any_other_window_unreported(win_id) {
            return false;
        }
        let same_srv = |srv: &ServerKey| crate::servers::runtime::same_peer_key(srv, here);
        let any_tab_here = Tracked::untracked(&self.tabs).iter().any(|t| same_srv(&t.server));
        let route_here = matches!(
            Tracked::untracked(&self.route),
            crate::Route::Session { server, .. } if same_srv(server)
        );
        let opening_here = Tracked::untracked(&self.opening).is_some();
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
        let mode = if parked_zero_tab {
            ReclaimMode::ParkedZeroTab
        } else {
            ReclaimMode::Active
        };
        self.prune_sessions_with_mode(mode)
    }

    fn prune_sessions_with_mode(&mut self, mode: ReclaimMode) -> bool {
        let parked_zero_tab = mode == ReclaimMode::ParkedZeroTab;
        let here = crate::servers::runtime::active(self).clone();
        let win_id = Tracked::untracked(&self.window).id.clone();
        if crate::windows::any_other_window_unreported(&win_id) {
            return false;
        }
        let stamp = self.clean_reclaim_stamp(&here, &win_id, mode);
        let needs_shrink = {
            let list = Tracked::untracked(&self.sessions);
            needs_sessions_shrink(list.len(), list.capacity(), parked_zero_tab)
        };
        if !needs_shrink && Tracked::untracked(&self.recent_page).clean_reclaim() == Some(stamp) {
            return false;
        }
        let policy = PrunePolicy::for_reclaim(mode);
        let keep = {
            let list = Tracked::untracked(&self.sessions);
            self.compute_session_keep_mask(&here, (0, 0), &[], policy, list)
                .filter(|k| k.iter().any(|&keep| !keep))
        };
        let Some(keep) = keep else {
            let shrunk = self.shrink_sessions_preserving_lineage(parked_zero_tab);
            let after = if shrunk { self.clean_reclaim_stamp(&here, &win_id, mode) } else { stamp };
            Tracked::untracked(&self.recent_page).set_clean_reclaim(Some(after));
            return shrunk;
        };
        commit_reclaim_prune(
            &mut self.sessions,
            &mut self.recent_page,
            &mut self.recent_reload,
            &keep,
            parked_zero_tab,
            Instant::now(),
        );
        self.session_search.invalidate();
        let after = self.clean_reclaim_stamp(&here, &win_id, mode);
        Tracked::untracked(&self.recent_page).set_clean_reclaim(Some(after));
        true
    }

    fn compute_session_keep_mask(
        &self,
        here: &ServerKey,
        (incoming_len, keep_incoming): (usize, usize),
        verify: &[String],
        policy: PrunePolicy,
        list: &[SessionInfo],
    ) -> Option<Vec<bool>> {
        let win_id = &Tracked::untracked(&self.window).id;
        if crate::windows::any_other_window_unreported(win_id) || !policy.should_prune(list) {
            return None;
        }
        let mut other_shown = crate::windows::other_windows_shown(win_id, here);
        crate::view::splits::keep(self, here, &mut other_shown);
        let has_manual_unread = self
            .kernel
            .slots
            .try_untracked(&crate::session_menu::MENUS)
            .is_some_and(|m| m.unread_generation() != 0);
        let recent_page = Tracked::untracked(&self.recent_page);
        let tabs = Tracked::untracked(&self.tabs);
        let route = Tracked::untracked(&self.route);
        let opening = Tracked::untracked(&self.opening);
        let running = Tracked::untracked(&self.running);
        let pending = Tracked::untracked(&self.pending);
        let requests = Tracked::untracked(&self.requests);
        let inboxes = Tracked::untracked(&self.inboxes);
        let unsent = Tracked::untracked(&self.unsent);
        let transcripts = Tracked::untracked(&self.transcripts);
        let stops = Tracked::untracked(&self.stops);
        let starts = Tracked::untracked(&self.queue.starts);
        let pins = self.kernel.slots.try_untracked(&crate::tabs::pins::PINS);
        let shells = self.kernel.slots.try_untracked(&crate::subagents::SHELLS);
        let same_srv = |srv: &ServerKey| crate::servers::runtime::same_peer_key(srv, here);

        let mut mask = KeepMaskBuilder::new(list, recent_page, incoming_len, keep_incoming);
        for tab in tabs {
            if !tab.is_draft() && same_srv(&tab.server) {
                mask.mark_family(&tab.id);
            }
        }
        if let Some(pins) = pins {
            for r in pins.doc.refs() {
                if same_srv(&r.server) {
                    mask.mark_family(&r.session_id);
                }
            }
        }
        for id in &other_shown {
            mask.mark_family(id);
        }
        if let crate::Route::Session { id, server } = route
            && same_srv(server)
        {
            mask.mark_family(id);
        }
        if let Some(opening) = opening.as_ref() {
            mask.mark_family(&opening.id);
            if let crate::Route::Session { id, server } = &opening.from
                && same_srv(server)
            {
                mask.mark_family(id);
            }
        }
        for id in running {
            mask.mark_family(id);
        }
        for p in pending {
            mask.mark_one(p.session());
        }
        for (sid, _) in requests {
            mask.mark_one(sid);
        }
        for (sid, inbox) in inboxes {
            if !inbox.items.is_empty() || inbox.compaction.is_some() {
                mask.mark_one(sid);
            }
        }
        for sid in unsent.session_ids() {
            mask.mark_one(sid);
        }
        for id in verify {
            mask.mark_one(id);
        }
        for sid in transcripts.keys() {
            mask.mark_family(sid);
        }
        if let Some(shells) = shells {
            for sh in shells.running() {
                mask.mark_one(&sh.session);
            }
            match &shells.activity.panel {
                crate::subagents::activity::Panel::Shell { shell, .. } => {
                    mask.mark_family(&shell.session);
                }
                crate::subagents::activity::Panel::Script { script, .. } => {
                    mask.mark_family(&script.session);
                }
                _ => {}
            }
            for key in shells.activity.stopping.keys() {
                mask.mark_one(key);
            }
            let scope = if self.live() { here.as_str() } else { "" };
            if let Some(tracker) = shells.jobs.get(scope) {
                for job in tracker.running() {
                    mask.mark_one(job.owner());
                    mask.mark_one(&job.session_id);
                }
            }
        }
        mask.mark_matching(|s| stops.has(&s.id) || starts.has(&s.id));
        let arch_limit = crate::inbox_model::ARCHIVED_LIMIT;
        for a in self.inbox_archived().iter().take(arch_limit) {
            mask.mark_one(&a.id);
        }
        Some(mask.finish(
            recent_page,
            policy,
            arch_limit,
            |id| has_manual_unread && crate::session_menu::unread::manual(self, here, id),
            || crate::shell::navigation::subagents::expanded(self, here).collect(),
        ))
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
            static ARMED_RELOAD: RefCell<ArmedReloads> =
                const { RefCell::new(ArmedReloads::new()) };
        }
        let now = Instant::now();
        let token = crate::windows::peer::token(self);
        let foreground =
            *crate::servers::runtime::active(self) == crate::servers::runtime::desired(self);
        let clock = *self.clock;
        let win = self.window.id.as_str();
        let reload = &mut self.recent_reload;
        let effect = ARMED_RELOAD
            .with(|v| v.borrow_mut().poll(reload, (win, token), foreground, now, clock));
        let due = match *reload {
            Reload::Scheduled(at) if now < at => Some(at),
            _ => None,
        };
        let force_arm = matches!(effect, Effect::Wake(_));
        if matches!(effect, Effect::Fetch)
            && let Source::Live { requests: Some(r), .. } = &*self.source
        {
            r.send(Request::Sessions { epoch: 0 }).ok();
        }
        if due.is_none()
            && self
                .kernel
                .slots
                .try_untracked(&RECENT_RELOAD_WAKE)
                .is_none_or(|s| s.pending.is_empty() && s.armed.is_none())
        {
            return;
        }
        let server = self.checkout.active_untracked().clone();
        let checkout = &self.checkout;
        let state = self.kernel.slots.get_or_default_mut_untracked(&RECENT_RELOAD_WAKE);
        state.pending.retain(|(k, at)| {
            *k != server && *at > now && checkout.keys_untracked_ref().any(|known| known == k)
        });
        if let Some(at) = due {
            state.pending.push((server, at));
        }
        reconcile_recent_reload_wake(state, now, force_arm, tx);
    }

    /// Drops removed, elapsed, or settled active-server entries when an idle stream poll skips
    /// [`Self::poll_recent_reload`], cancelling `RECENT_RELOAD_WAKE_KEY` once none remain.
    pub(crate) fn prune_recent_reload_wake(&mut self, tx: &mut rune::Tx) {
        if self
            .kernel
            .slots
            .try_untracked(&RECENT_RELOAD_WAKE)
            .is_none_or(|s| s.pending.is_empty() && s.armed.is_none())
        {
            return;
        }
        let now = Instant::now();
        let active_idle = !matches!(self.recent_reload, Reload::Scheduled(_));
        let checkout = &self.checkout;
        let active = checkout.active_untracked();
        let state = self.kernel.slots.get_or_default_mut_untracked(&RECENT_RELOAD_WAKE);
        state.pending.retain(|(k, at)| {
            !(active_idle && k == active)
                && *at > now
                && checkout.keys_untracked_ref().any(|known| known == k)
        });
        reconcile_recent_reload_wake(state, now, false, tx);
    }
}
