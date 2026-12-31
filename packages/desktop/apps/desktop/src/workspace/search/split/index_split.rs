//! Dedicated lazy WebAssembly code-splitting boundary (`#[rune::split("session_search")]`) for
//! `opencode_feature_switcher::search_index` (`SessionSearchHost`, index building/querying,
//! polling, and idle eviction), decoupled from `#[rune::split("switcher")]`.
//!
//! `impl SessionSearchHost for App` lives here across all targets with only the narrow methods
//! used by `search_index`, avoiding any reference to `<App as SwitcherHost>`'s vtable in
//! `session_search.wasm` or `shared.wasm`. Native desktop builds call `search_index::*` directly
//! through `SwitcherModule`; unsplit web builds additionally call `search_index::install_hooks()`
//! before Frame 0. On split `wasm32`, per-window loader state lives inside `SWITCHER_SPLIT` (`0`
//! new `App` fields, `0` new `StateSlots`, `0` new explicitly declared `WakeKey`s —
//! `SplitSlot::new_with` calls `mint_wake_key()`).

// `deny` instead of `forbid`: `#[rune::split]` expands `#[allow(unsafe_code)]` with
// `link_section` / `extern "C"` glue under `all(target_arch = "wasm32", rune_wasm_split)`.
#![deny(unsafe_code)]

use opencode_feature_switcher::Switcher;
use opencode_feature_switcher::search_index::{SessionSearch, SessionSearchHost};
use rune::{Tracked, Waker};

use super::SWITCHER;
use crate::{App, Route};

impl SessionSearchHost for App {
    crate::kernel::impl_app_slot_methods!(SWITCHER => get: switcher, mut: switcher_mut -> Switcher);
    crate::kernel::impl_app_field_methods!(session_search => get: session_search, mut: session_search_mut -> SessionSearch);
    crate::kernel::delegate_app_host_methods!(sessions, session_active_ms, project_for_session);
    crate::kernel::forward_app_methods! { fn view_runs(&self) -> u64; }

    fn sessions_version(&self) -> (u64, u64) {
        let (id, ver) = crate::session_viewed::sessions_version_excluding_viewed(self);
        (id, ver.wrapping_add(Tracked::version(&self.recent_page)))
    }
    fn projects_version(&self) -> (u64, u64) { (Tracked::id(&self.projects), Tracked::version(&self.projects)) }
    fn home_search_active(&self) -> bool {
        matches!(*self.route, Route::Home) && !self.search.text.trim().is_empty()
    }
    fn clock(&self) -> f64 { *self.clock }
    fn peer_waker(&self) -> Option<Waker> { crate::windows::peer::waker(self) }
}

#[cfg(all(target_arch = "wasm32", rune_wasm_split))]
pub(super) use imp::{
    SessionSearchSplit, cancel_if_unwanted, is_loading, is_ready, maybe_schedule_query,
    poll_session_search, request_load, rest, setup_waker, try_find_sessions, try_is_building,
};

#[cfg(all(target_arch = "wasm32", rune_wasm_split))]
mod imp {
    use std::cell::{Cell, RefCell};
    use std::sync::{Arc, OnceLock};

    use opencode_feature_switcher::search_index::{self, HookLoadState};
    use opencode_feature_switcher::{Scope, SwitcherMode};
    use rune::split::{SplitSlot, slot};
    use rune::tracked::Paused;
    use rune::{Tracked, Tx, Waker};

    use super::super::{FindSessionsFn, SWITCHER, SWITCHER_SPLIT, lazy};
    use crate::surfaces::split::{
        LoadPhase, WakeGate, arm_deadline, build_poll_waker, slot_failed_stale, wake_app,
    };
    use crate::{App, Route};

    static LOADED_MODULE: OnceLock<SessionSearchModule> = OnceLock::new();

    thread_local! {
        static WAKE: RefCell<Option<Waker>> = const { RefCell::new(None) };
    }

    #[derive(Clone, Copy)]
    struct SessionSearchModule {
        poll: fn(&mut App, f64, &mut Tx) -> bool,
        rest: fn(&mut App),
        find_sessions: FindSessionsFn,
        is_building: fn(&App) -> bool,
    }

    fn build_module() -> SessionSearchModule {
        crate::workspace::search::unicode_split::request_unicode_ops();
        search_index::install_hooks();
        SessionSearchModule {
            poll: |s, now, tx| search_index::poll(s, now, tx),
            rest: |s| search_index::rest(s),
            find_sessions: |s, scope, q, limit| search_index::find_sessions(s, scope, q, limit),
            is_building: |s| search_index::is_building(s),
        }
    }

    mod loader {
        use super::{SessionSearchModule, build_module};

        #[rune::split("session_search")]
        pub(super) async fn load_session_search_module() -> SessionSearchModule { build_module() }
    }

    enum Outcome {
        Pending { due: Option<f64>, retried: bool },
        Failed { transitioned: bool },
        Ready { became_ready: bool },
    }

    struct PollStep { changed: bool, outcome: Outcome }

    /// Per-window loader slot, query-hash deduplication, and wake gate inside `SWITCHER_SPLIT`.
    pub(in super::super) struct SessionSearchSplit {
        slot: SplitSlot<SessionSearchModule>,
        phase: LoadPhase,
        schedule_poll: Option<Waker>,
        wake_gate: Arc<WakeGate>,
        last_query_hash: Option<u64>,
        queued_query_hash: Cell<Option<u64>>,
    }

    impl Default for SessionSearchSplit {
        fn default() -> Self {
            Self {
                slot: slot(loader::load_session_search_module),
                phase: LoadPhase::Idle,
                schedule_poll: None,
                wake_gate: Arc::default(),
                last_query_hash: None,
                queued_query_hash: Cell::new(None),
            }
        }
    }

    // `apps/web` never calls `scheduler.run_close`; disarm deadline timers and detach the slot waker.
    impl Drop for SessionSearchSplit {
        fn drop(&mut self) {
            self.wake_gate.disarm();
            self.slot.clear_waker();
        }
    }

    impl SessionSearchSplit {
        #[inline]
        fn ready_module(&self) -> Option<SessionSearchModule> {
            (self.phase == LoadPhase::Initialized).then(|| self.slot.value().copied()).flatten()
        }
        #[inline]
        fn is_active(&self) -> bool { self.slot.is_loading() || self.slot.is_waiting_retry() }
        #[inline]
        fn is_stale(&self) -> bool {
            matches!(self.phase, LoadPhase::Failed { stale: true }) || slot_failed_stale(&self.slot) == Some(true)
        }
        #[inline]
        fn is_settled_terminal(&self) -> bool {
            self.phase == LoadPhase::Initialized
                || self.slot.value().is_some()
                || LOADED_MODULE.get().is_some()
                || self.is_stale()
        }
        fn clear_waker(&mut self) {
            self.wake_gate.disarm();
            self.schedule_poll = None;
            self.slot.clear_waker();
        }
        fn begin_request(&mut self, allow_retry: bool, hash: Option<u64>) {
            match self.phase {
                LoadPhase::Idle => {
                    let retry = self.slot.is_failed();
                    if retry { self.wake_gate.disarm(); }
                    if let Some(h) = hash { self.last_query_hash = Some(h); }
                    search_index::set_attempted_query_hash(self.last_query_hash);
                    self.phase = LoadPhase::Requested { retry };
                }
                LoadPhase::Failed { stale: false } if allow_retry => {
                    self.wake_gate.disarm();
                    if let Some(h) = hash { self.last_query_hash = Some(h); }
                    search_index::set_attempted_query_hash(self.last_query_hash);
                    self.phase = LoadPhase::Requested { retry: true };
                }
                LoadPhase::Requested { .. } | LoadPhase::Initialized | LoadPhase::Failed { .. } => {}
            }
        }
        fn drive_load(&mut self, tx: &mut Tx) -> bool {
            match self.phase {
                LoadPhase::Requested { .. } if self.slot.is_idle() => {
                    self.phase = LoadPhase::Requested { retry: false };
                    self.slot.load(tx)
                }
                LoadPhase::Requested { retry: true } if self.slot.is_failed() && !self.is_stale() => {
                    self.phase = LoadPhase::Requested { retry: false };
                    self.slot.retry(tx)
                }
                _ => false,
            }
        }
    }

    fn set_registered_waker(waker: Option<Waker>) {
        WAKE.with(|c| if let Ok(mut slot) = c.try_borrow_mut() { *slot = waker; });
    }

    fn wake_registered() {
        let wake = WAKE.with(|c| c.try_borrow().ok().and_then(|slot| slot.clone()));
        if let Some(wake) = wake { wake(); }
    }

    #[inline]
    fn ready_module(s: &App) -> Option<SessionSearchModule> {
        LOADED_MODULE.get().copied().or_else(|| s.kernel.slots.try_untracked(&SWITCHER_SPLIT)?.index.ready_module())
    }

    #[inline]
    pub(in super::super) fn is_ready(s: &App) -> bool { ready_module(s).is_some() }

    fn wants_load(s: &App) -> bool {
        let palette = s.kernel.slots.try_untracked(&SWITCHER)
            .is_some_and(|sw| sw.is_open() && sw.mode != SwitcherMode::Commands);
        let home = matches!(Tracked::untracked(&s.route), Route::Home)
            && !Tracked::untracked(&s.search).text.trim().is_empty();
        palette || home || s.session_search.has_pending_work() || lazy::pending_wants_session_search(s)
    }

    fn active_query_hash(s: &App) -> Option<u64> {
        if let Some(h) = s.kernel.slots.try_untracked(&SWITCHER).and_then(|sw| {
            (sw.is_open() && sw.mode != SwitcherMode::Commands).then(|| {
                let q = sw.query();
                (!q.is_empty()).then(|| search_index::hash_query(q))
            })
        }) {
            return h;
        }
        let home_q = Tracked::untracked(&s.search).text.trim();
        (!home_q.is_empty() && matches!(Tracked::untracked(&s.route), Route::Home))
            .then(|| search_index::hash_query(home_q))
    }

    pub(in super::super) fn setup_waker(s: &mut App, w: Waker) {
        search_index::register_wake(wake_registered);
        let idx = &mut s.kernel.slots.get_or_default_mut_untracked(&SWITCHER_SPLIT).index;
        if idx.schedule_poll.is_none() && !idx.is_settled_terminal() {
            set_registered_waker(Some(Arc::clone(&w)));
            idx.slot.set_waker(w);
        }
    }

    fn ensure_waker(s: &mut App) {
        search_index::register_wake(wake_registered);
        let needs = s.kernel.slots.try_untracked(&SWITCHER_SPLIT)
            .is_none_or(|st| st.index.schedule_poll.is_none() && !st.index.is_settled_terminal());
        if !needs { return; }
        let schedule = build_poll_waker(s, poll_from_waker);
        let idx = &mut s.kernel.slots.get_or_default_mut_untracked(&SWITCHER_SPLIT).index;
        if idx.schedule_poll.is_none() && !idx.is_settled_terminal() {
            set_registered_waker(Some(Arc::clone(&schedule)));
            idx.schedule_poll = Some(Arc::clone(&schedule));
            idx.slot.set_waker(schedule);
        }
    }

    fn schedule_poll_now(s: &App) {
        if let Some(wake) = s.kernel.slots.try_untracked(&SWITCHER_SPLIT).and_then(|st| st.index.schedule_poll.clone()) {
            wake();
            return;
        }
        let _paused = Paused::new();
        s.later(Box::new(|app: &mut App, tx: &mut Tx| { let _polled = poll_session_search(app, tx.clock(), tx); }));
    }

    fn sync_wake(s: &App, tx: &mut Tx, due: Option<f64>) {
        let valid = due.filter(|d| d.is_finite());
        let wake_key = s.kernel.slots.try_untracked(&SWITCHER_SPLIT).map(|st| {
            let idx = &st.index;
            match idx.schedule_poll.as_ref() {
                Some(schedule) => arm_deadline(&idx.wake_gate, schedule, valid, tx.clock()),
                None => idx.wake_gate.disarm(),
            }
            idx.slot.wake_key()
        });
        if let Some(key) = wake_key {
            match valid {
                Some(d) => tx.wake_at_key(key, d),
                None => tx.cancel_wake(key),
            }
        }
    }

    pub(in super::super) fn is_loading(s: &App) -> bool {
        let idx = &s.kernel.slots.get(&SWITCHER_SPLIT).index;
        if idx.ready_module().is_some() || LOADED_MODULE.get().is_some() { return false; }
        idx.phase.is_requested()
            || idx.is_active()
            || (!matches!(idx.phase, LoadPhase::Failed { stale: true }) && idx.queued_query_hash.get().is_some())
    }

    pub(in super::super) fn maybe_schedule_query(s: &App, q: &str) {
        let trimmed = q.trim();
        if trimmed.is_empty() { return; }
        let idx = &s.kernel.slots.get(&SWITCHER_SPLIT).index;
        if idx.ready_module().is_some() || LOADED_MODULE.get().is_some() { return; }
        let h = search_index::hash_query(trimmed);
        let can_start = (idx.phase == LoadPhase::Idle && idx.slot.is_idle())
            || (matches!(idx.phase, LoadPhase::Failed { stale: false }) && idx.last_query_hash != Some(h));
        if can_start && idx.queued_query_hash.get() != Some(h) {
            idx.queued_query_hash.set(Some(h));
            let _paused = Paused::new();
            s.later(Box::new(move |app, tx| ensure_query_loaded(app, h, tx)));
        }
    }

    fn ensure_query_loaded(s: &mut App, query_hash: u64, tx: &mut Tx) {
        if ready_module(s).is_some() { return; }
        let wanted = wants_load(s);
        let (cleared, allow_retry) = {
            let idx = &mut s.kernel.slots.get_or_default_mut_untracked(&SWITCHER_SPLIT).index;
            let cleared = idx.queued_query_hash.get() == Some(query_hash);
            if cleared { idx.queued_query_hash.set(None); }
            let retry = match idx.phase {
                _ if !wanted => None,
                LoadPhase::Failed { stale: false } if idx.last_query_hash != Some(query_hash) => {
                    idx.last_query_hash = Some(query_hash); Some(true)
                }
                LoadPhase::Idle => { idx.last_query_hash = Some(query_hash); Some(false) }
                LoadPhase::Requested { .. } => {
                    if idx.last_query_hash.is_none() {
                        idx.last_query_hash = Some(query_hash);
                        search_index::set_attempted_query_hash(Some(query_hash));
                    }
                    None
                }
                LoadPhase::Initialized | LoadPhase::Failed { .. } => None,
            };
            (cleared, retry)
        };
        if let Some(retry) = allow_retry { request_load(s, retry, Some(tx)); }
        else if cleared { s.kernel.slots.touch(&SWITCHER_SPLIT); }
    }

    pub(in super::super) fn request_load(s: &mut App, allow_retry: bool, mut tx: Option<&mut Tx>) {
        if ready_module(s).is_some() { return; }
        if !wants_load(s) { cancel_if_unwanted(s, tx); return; }
        let eligible = s.kernel.slots.try_untracked(&SWITCHER_SPLIT)
            .is_none_or(|st| !st.index.is_settled_terminal() && (allow_retry || !st.index.phase.is_failed()));
        if !eligible { return; }
        crate::workspace::search::unicode_split::request_unicode_ops();
        ensure_waker(s);
        let active_hash = active_query_hash(s);
        let (changed, entered_loading, settled, need_later, due) = {
            let idx = &mut s.kernel.slots.get_or_default_mut_untracked(&SWITCHER_SPLIT).index;
            let prev = idx.phase;
            idx.begin_request(allow_retry, active_hash);
            let mut need_later = false;
            let drove = match tx.as_deref_mut() {
                Some(t) if idx.phase.is_requested() => idx.drive_load(t),
                Some(_) => false,
                None if idx.phase.is_requested() => {
                    if idx.slot.is_failed() { idx.phase = LoadPhase::Requested { retry: true }; }
                    need_later = true;
                    false
                }
                None => false,
            };
            let entered = idx.phase != prev && idx.phase.is_requested();
            if entered { search_index::set_load_state(HookLoadState::Loading); }
            let settled = idx.slot.value().is_some() || idx.slot.is_failed();
            let due = (!settled && idx.is_active()).then(|| idx.slot.next_wake_at()).flatten();
            (drove || idx.phase != prev, entered, settled, need_later, due)
        };
        if entered_loading { s.session_search.invalidate(); }
        if changed { s.kernel.slots.touch(&SWITCHER_SPLIT); }
        match tx {
            Some(t) if settled => { let _polled = poll_slot(s, t); }
            Some(t) => { sync_wake(s, t, due); if changed { wake_app(s); } }
            None if need_later || settled => schedule_poll_now(s),
            None => {}
        }
    }

    pub(in super::super) fn cancel_if_unwanted(s: &mut App, tx: Option<&mut Tx>) {
        if ready_module(s).is_some() || wants_load(s) { return; }
        let active = s.kernel.slots.try_untracked(&SWITCHER_SPLIT)
            .is_some_and(|st| st.index.is_active() || st.index.phase.is_requested() || st.index.slot.value().is_some());
        if !active { return; }
        match tx {
            Some(t) => { let _polled = poll_slot(s, t); }
            None => schedule_poll_now(s),
        }
    }

    fn settle_slot(idx: &mut SessionSearchSplit, prev: LoadPhase, changed: bool, active: bool) -> PollStep {
        if let Some(module) = idx.slot.value().copied() {
            let became_ready = idx.phase != LoadPhase::Initialized;
            if became_ready {
                idx.phase = LoadPhase::Initialized;
                idx.last_query_hash = None;
                idx.queued_query_hash.set(None);
                idx.clear_waker();
                set_registered_waker(None);
                let _cached = LOADED_MODULE.set(module);
            }
            search_index::set_load_state(HookLoadState::Ready);
            return PollStep { changed: changed || idx.phase != prev, outcome: Outcome::Ready { became_ready } };
        }
        if let Some(stale) = slot_failed_stale(&idx.slot) {
            if stale { idx.clear_waker(); set_registered_waker(None); } else { idx.wake_gate.disarm(); }
            let next = LoadPhase::Failed { stale };
            let transitioned = idx.phase != next;
            if transitioned { idx.phase = next; }
            search_index::set_load_state(HookLoadState::Failed { stale });
            return PollStep { changed: changed || transitioned, outcome: Outcome::Failed { transitioned } };
        }
        let loading = active && (idx.is_active() || idx.phase.is_requested());
        search_index::set_load_state(if loading { HookLoadState::Loading } else { HookLoadState::Idle });
        let due = (active && idx.is_active()).then(|| idx.slot.next_wake_at()).flatten();
        PollStep { changed: changed || idx.phase != prev, outcome: Outcome::Pending { due, retried: prev.is_failed() && idx.phase.is_requested() } }
    }

    fn step_slot(s: &mut App, tx: &mut Tx, wants: bool, req_hash: Option<u64>, active_hash: Option<u64>) -> PollStep {
        let idx = &mut s.kernel.slots.get_or_default_mut_untracked(&SWITCHER_SPLIT).index;
        let prev = idx.phase;
        if idx.slot.value().is_some() { return settle_slot(idx, prev, false, wants); }
        if !wants {
            idx.wake_gate.disarm();
            idx.queued_query_hash.set(None);
            if matches!(idx.phase, LoadPhase::Failed { stale: false }) { idx.last_query_hash = None; search_index::clear_requested_query(); }
            let reset = idx.is_active() && idx.slot.reset(tx);
            if reset { idx.phase = LoadPhase::Idle; }
            else if idx.phase.is_requested() && !idx.is_active() {
                idx.phase = slot_failed_stale(&idx.slot).map_or(LoadPhase::Idle, |stale| LoadPhase::Failed { stale });
            }
            return settle_slot(idx, prev, reset, false);
        }
        let mut started = false;
        if !idx.is_settled_terminal() {
            let allow_retry = matches!(idx.phase, LoadPhase::Failed { stale: false })
                && req_hash.is_some_and(|h| active_hash == Some(h) && idx.last_query_hash != Some(h));
            let hash = if allow_retry { req_hash } else if idx.last_query_hash.is_none() { req_hash.or(active_hash) } else { None };
            idx.begin_request(allow_retry, hash);
            started = idx.drive_load(tx);
        }
        let polled = !started && idx.slot.poll(tx);
        settle_slot(idx, prev, started || polled, true)
    }

    fn sync_loaded_local(s: &mut App, tx: &mut Tx) -> bool {
        let settled = s.kernel.slots.try_get_mut_untracked(&SWITCHER_SPLIT).is_some_and(|st| {
            let idx = &mut st.index;
            if idx.phase == LoadPhase::Initialized && !idx.is_active() { return false; }
            idx.phase = LoadPhase::Initialized;
            idx.last_query_hash = None;
            idx.queued_query_hash.set(None);
            idx.clear_waker();
            let _reset = idx.is_active() && idx.slot.reset(tx);
            true
        });
        if settled {
            search_index::set_load_state(HookLoadState::Ready);
            s.kernel.slots.touch(&SWITCHER_SPLIT);
            sync_wake(s, tx, None);
            s.session_search.invalidate();
        }
        settled
    }

    fn poll_slot(s: &mut App, tx: &mut Tx) -> bool {
        if LOADED_MODULE.get().is_some() { return sync_loaded_local(s, tx); }
        let wants = wants_load(s);
        let active_hash = wants.then(|| active_query_hash(s)).flatten();
        let can_take_req = !wants
            || s.kernel.slots.try_untracked(&SWITCHER_SPLIT)
                .is_none_or(|st| !st.index.is_active() && !st.index.phase.is_requested());
        let raw_req = if can_take_req { search_index::take_requested_query_hash() } else { None };
        let req_hash = raw_req.filter(|&h| active_hash == Some(h));
        let (needs_step, need_start, clear_hashes) = match s.kernel.slots.try_untracked(&SWITCHER_SPLIT) {
            Some(st) => {
                let idx = &st.index;
                let retryable = matches!(idx.phase, LoadPhase::Failed { stale: false });
                let ready = idx.ready_module().is_some();
                (
                    idx.is_active() || idx.phase.is_requested() || (idx.slot.value().is_some() && !ready),
                    wants && !ready && (idx.phase == LoadPhase::Idle || (retryable && req_hash.is_some_and(|h| idx.last_query_hash != Some(h)))),
                    !wants && retryable && (idx.last_query_hash.is_some() || idx.queued_query_hash.get().is_some()),
                )
            }
            None => (false, wants, false),
        };
        if !wants && !needs_step {
            if clear_hashes && let Some(st) = s.kernel.slots.try_get_mut_untracked(&SWITCHER_SPLIT) {
                st.index.last_query_hash = None;
                st.index.queued_query_hash.set(None);
            }
            if raw_req.is_some() || clear_hashes { search_index::clear_requested_query(); }
            return false;
        }
        if !needs_step && !need_start { return false; }
        if wants {
            crate::workspace::search::unicode_split::request_unicode_ops();
            ensure_waker(s);
        }
        let step = step_slot(s, tx, wants, req_hash, active_hash);
        if step.changed { s.kernel.slots.touch(&SWITCHER_SPLIT); }
        match step.outcome {
            Outcome::Pending { due, retried } => {
                sync_wake(s, tx, due);
                if retried { s.session_search.invalidate(); wake_app(s); }
                step.changed
            }
            Outcome::Failed { transitioned } => {
                sync_wake(s, tx, None);
                if transitioned {
                    s.session_search.invalidate();
                    wake_app(s);
                    if wants && search_index::has_requested_query() {
                        let current_differs = active_hash.is_some()
                            && s.kernel.slots.try_untracked(&SWITCHER_SPLIT)
                                .is_some_and(|st| st.index.last_query_hash != active_hash);
                        if current_differs { schedule_poll_now(s); }
                        else { let _stale = search_index::take_requested_query_hash(); }
                    }
                }
                step.changed
            }
            Outcome::Ready { became_ready } => {
                sync_wake(s, tx, None);
                if became_ready { s.session_search.invalidate(); tx.instant(); wake_app(s); }
                step.changed || became_ready
            }
        }
    }

    fn poll_from_waker(s: &mut App, tx: &mut Tx) -> bool { poll_session_search(s, tx.clock(), tx) }

    pub(in super::super) fn poll_session_search(s: &mut App, now: f64, tx: &mut Tx) -> bool {
        let mut changed = poll_slot(s, tx);
        if let Some(module) = ready_module(s) { changed |= (module.poll)(s, now, tx); }
        changed
    }

    pub(in super::super) fn rest(s: &mut App) {
        if let Some(module) = ready_module(s) { (module.rest)(s); }
    }

    pub(in super::super) fn try_find_sessions(s: &App, scope: Scope, q: &str, limit: usize) -> Option<Vec<(i32, i64, Box<str>)>> {
        ready_module(s).map(|module| (module.find_sessions)(s, scope, q, limit))
    }

    pub(in super::super) fn try_is_building(s: &App) -> Option<bool> {
        ready_module(s).map(|module| (module.is_building)(s))
    }
}
