//! Lazy Wasm split boundary (`#[rune::split("composer_guards")]`) shared by the rare composer
//! recovery, quota-limit, and deep-link UIs: `location_missing` (card/view/move
//! lifecycle and catalog recovery), `go_limit` (refusal decoding, tray view, and Go model reload),
//! `free_limit` (panel view), `deep_links` (confirmation dialog and link drain on `wasm32`), and
//! `turn_notices` (`session_view::{compaction, turn_errors}` cards and dividers on split `wasm32`).
//!
//! Lightweight slots (`LOCATION_MISSING`, `GO_LIMIT`, `FREE_LIMIT`, `LOOKUPS`)
//! and `O(1)` fast-path predicates stay eager in `main.wasm` so idle sessions never download this
//! chunk. On native desktop and unsplit web builds, [`eager_module`] returns the `OnceLock`-cached
//! `Copy` vtable synchronously with zero deferral.

// `deny` instead of `forbid`: `#[rune::split]` expands `#[allow(unsafe_code)]` with
// `#[unsafe(link_section)]` / `extern "C"` under `all(target_arch = "wasm32", rune_wasm_split)`.
#![deny(unsafe_code)]

#[cfg(all(target_arch = "wasm32", rune_wasm_split))]
mod actions;
pub(crate) mod location;
#[cfg(all(target_arch = "wasm32", rune_wasm_split))]
mod pending;
#[cfg(all(target_arch = "wasm32", rune_wasm_split))]
mod ui;
mod vtable;

#[cfg(not(all(target_arch = "wasm32", rune_wasm_split)))]
use std::sync::OnceLock;

use opencode_kernel::Slot;
use rune::Waker;
use rune::split::{SplitSlot, slot};

use crate::App;
use crate::surfaces::split::LoadPhase;
pub(crate) use vtable::ComposerGuardsModule;

/// Per-window split slot and lazy coordination state (`0` new `App` fields).
pub(super) static COMPOSER_GUARDS_SPLIT: Slot<ComposerGuardsSplit> = Slot::new_untracked_mut();

/// Per-window loader slot and lazy coordination state stored in [`COMPOSER_GUARDS_SPLIT`].
pub(crate) struct ComposerGuardsSplit {
    #[cfg_attr(not(all(target_arch = "wasm32", rune_wasm_split)), allow(dead_code))]
    slot: SplitSlot<ComposerGuardsModule>,
    #[cfg(all(target_arch = "wasm32", rune_wasm_split))]
    lazy: lazy::State,
    #[cfg_attr(not(all(target_arch = "wasm32", rune_wasm_split)), allow(dead_code))]
    phase: LoadPhase,
}

impl Default for ComposerGuardsSplit {
    fn default() -> Self {
        Self {
            slot: slot(load_composer_guards_module),
            #[cfg(all(target_arch = "wasm32", rune_wasm_split))]
            lazy: lazy::State::default(),
            phase: LoadPhase::Idle,
        }
    }
}

#[rune::split("composer_guards")]
pub(crate) async fn load_composer_guards_module() -> ComposerGuardsModule {
    #[cfg(all(target_arch = "wasm32", rune_wasm_split))]
    session_view::compaction::install_split_hooks::<App>();
    vtable::build_module()
}

#[cfg(not(all(target_arch = "wasm32", rune_wasm_split)))]
#[inline]
pub(crate) fn eager_module() -> ComposerGuardsModule {
    static MOD: OnceLock<ComposerGuardsModule> = OnceLock::new();
    *MOD.get_or_init(vtable::build_module)
}

#[cfg(all(target_arch = "wasm32", rune_wasm_split))]
#[inline]
pub(crate) fn ready_module(s: &App) -> Option<ComposerGuardsModule> {
    let st = s.kernel.slots.try_untracked(&COMPOSER_GUARDS_SPLIT)?;
    (st.phase == LoadPhase::Initialized).then(|| st.slot.value().copied()).flatten()
}

/// Wires the window waker (and, on split `wasm32`, a `jobs.poll`-backed `App::deliverer` wake so
/// chunk completion and retry deadlines run even while `location_missing.poll` is gated by
/// `SKIP_QUIET`, plus the `session_view::compaction` turn-notices host callbacks).
pub(super) fn setup_waker(s: &mut App, w: Waker) {
    #[cfg(all(target_arch = "wasm32", rune_wasm_split))]
    {
        rune::split::set_stale_build_waker(w);
        lazy::setup_waker(s);
    }
    #[cfg(not(all(target_arch = "wasm32", rune_wasm_split)))]
    {
        rune::split::set_stale_build_waker(w.clone());
        let st = s.kernel.slots.get_or_default_mut_untracked(&COMPOSER_GUARDS_SPLIT);
        st.slot.set_waker(w);
        st.phase = LoadPhase::Initialized;
    }
}

#[cfg(all(target_arch = "wasm32", rune_wasm_split))]
pub(super) fn on_close(s: &mut App) { lazy::on_close(s); }

#[cfg(all(target_arch = "wasm32", rune_wasm_split))]
pub(crate) mod lazy {
    use std::cell::RefCell;
    use std::collections::VecDeque;
    use std::sync::Arc;

    use opencode_kernel::Slot;
    use opencode_kit::servers::ServerKey;
    use rune::{Tx, Waker};
    use session_view::compaction::{self, TurnNoticesLoadState, set_load_state};

    use super::super::LOCATION_MISSING;
    use super::actions::execute_batch;
    pub(crate) use super::actions::{
        cancel_for_server, cancel_go_for_session, enqueue_go_failure,
        enqueue_location_recover, enqueue_picker_settled,
        enqueue_worktree_picked, ensure_free_limit_loading,
        has_pending_deep_link, on_go_model_changed,
        pending_go_tray_version,
        render_deep_link_dialog,
        render_free_limit_panel, render_go_limit_tray, render_location_panel,
        request_deep_links_drain,
    };
    pub(super) use super::actions::dismiss_go_limit;
    pub(crate) use super::pending::server_key_allowed;
    use super::pending::{
        PendingDeepLinkDrain, PendingGoFailure, PendingLocationAction, PendingRecover,
        ReplayBatch, SURFACE_NAME, StaleGoTray, WakeGate,
        arm_wake_timer, deep_link_surface_is_clear, surface_is_clear,
    };
    use super::ui::{FreeLimitUi, free_limit_ui_from_slot, set_free_limit_ui};
    use super::{COMPOSER_GUARDS_SPLIT, ComposerGuardsModule, ComposerGuardsSplit, ready_module};
    use crate::App;
    use crate::surfaces::split::hook_driver::{invalidate_instant, reload_or_toast};
    use crate::surfaces::split::{LoadPhase, build_poll_waker, slot_failed_stale, toast_load_failure, wake_app};

    const TURN_NOTICES_SURFACE: &str = "turn notices";
    enum NoticesHost { Pending, Open(Waker), Closed }
    thread_local! { static NOTICES_HOST: RefCell<NoticesHost> = const { RefCell::new(NoticesHost::Pending) }; }

    fn notices_closed() -> bool { NOTICES_HOST.with(|c| matches!(&*c.borrow(), NoticesHost::Closed)) }

    fn wake_turn_notices() {
        let wake = NOTICES_HOST.with(|c| match &*c.borrow() {
            NoticesHost::Open(w) => Some(Arc::clone(w)),
            NoticesHost::Pending | NoticesHost::Closed => None,
        });
        if let Some(wake) = wake { wake(); }
    }

    fn turn_notices_state(st: &ComposerGuardsSplit) -> TurnNoticesLoadState {
        if st.phase == LoadPhase::Initialized { return TurnNoticesLoadState::Ready; }
        if let Some(stale) = slot_failed_stale(&st.slot) && (!st.phase.is_requested() || stale) { return TurnNoticesLoadState::Failed { stale }; }
        match st.phase {
            LoadPhase::Idle => TurnNoticesLoadState::Idle,
            LoadPhase::Requested { .. } => TurnNoticesLoadState::Loading,
            LoadPhase::Initialized => TurnNoticesLoadState::Ready,
            LoadPhase::Failed { stale } => TurnNoticesLoadState::Failed { stale },
        }
    }

    fn begin_request(st: &mut ComposerGuardsSplit, explicit: bool, allow_retry: bool) -> bool {
        st.lazy.explicit_request |= explicit;
        let retry = match st.phase {
            LoadPhase::Idle => slot_failed_stale(&st.slot) == Some(false),
            LoadPhase::Failed { stale: false } if explicit || allow_retry => true,
            LoadPhase::Requested { .. } | LoadPhase::Initialized | LoadPhase::Failed { .. } => return false,
        };
        if retry { st.lazy.failure_toast_shown = false; st.lazy.wake_gate.disarm(); }
        st.phase = LoadPhase::Requested { retry };
        true
    }

    #[derive(Default)]
    pub(super) struct State {
        pub(super) schedule_poll: Option<Waker>,
        pub(super) wake_gate: Arc<WakeGate>,
        pub(super) pending_recover: VecDeque<PendingRecover>,
        pub(super) pending_location: VecDeque<PendingLocationAction>,
        pub(super) pending_deep_link: Option<PendingDeepLinkDrain>,
        pub(super) pending_go: Option<PendingGoFailure>,
        pub(super) stale_go: Option<StaleGoTray>,
        explicit_request: bool,
        failure_toast_shown: bool,
    }

    impl State {
        fn has_replayable_pending(&self) -> bool {
            !self.pending_recover.is_empty()
                || !self.pending_location.is_empty()
                || self.pending_deep_link.is_some()
                || self.pending_go.is_some()
        }

        fn has_any_pending(&self) -> bool {
            self.has_replayable_pending() || self.stale_go.is_some()
        }

        pub(super) fn has_valid_go_tray_for(&self, s: &App, server: &ServerKey, session_id: &str, tracked: bool) -> bool {
            self.pending_go.as_ref().is_some_and(|p| {
                p.always_shows_tray && p.matches_session(server, session_id) && p.is_valid(s, tracked)
            }) || self.stale_go.as_ref().is_some_and(|st| {
                st.matches_session(server, session_id) && st.is_valid(s, tracked)
            })
        }
    }

    #[derive(Clone, Copy)]
    enum Outcome {
        Pending { loading: bool },
        Failed { stale: bool, show_toast: bool },
        Ready { became_ready: bool },
    }

    #[derive(Clone, Copy, Default)]
    pub(super) struct TouchMask {
        pub(super) go: bool,
    }

    impl TouchMask {
        pub(super) fn apply(self, s: &App) {
            if self.go { touch_if_present(s, &crate::go_limit::GO_LIMIT); }
        }
    }

    #[derive(Default)]
    struct PrunePlan {
        invalid_recover: Vec<bool>,
        invalid_location: Vec<bool>,
        drop_deep_link: bool,
        drop_go: bool,
        drop_stale_go: bool,
    }

    impl PrunePlan {
        fn any(&self) -> bool {
            self.invalid_recover.iter().any(|&b| b)
                || self.invalid_location.iter().any(|&b| b)
                || self.drop_deep_link
                || self.drop_go
                || self.drop_stale_go
        }
    }

    struct PollStep {
        changed: bool,
        touches: TouchMask,
        outcome: Outcome,
        module: Option<ComposerGuardsModule>,
        batch: Option<ReplayBatch>,
        free_ui: FreeLimitUi,
        notices_state: TurnNoticesLoadState,
    }

    pub(super) fn touch_if_present<T: 'static>(s: &App, slot: &'static Slot<T>) {
        if s.kernel.slots.try_untracked(slot).is_some() {
            s.kernel.slots.touch(slot);
        }
    }

    fn touch_active_guard_slots(s: &App, mask: TouchMask) {
        mask.apply(s);
        if s.kernel.slots.try_untracked(&LOCATION_MISSING).is_some_and(|st| st.is_active()) {
            s.kernel.slots.touch(&LOCATION_MISSING);
        }
        if !mask.go
            && s.kernel
                .slots
                .try_untracked(&crate::go_limit::GO_LIMIT)
                .is_some_and(|g| !matches!(g.state, crate::go_limit::State::Hidden))
        {
            s.kernel.slots.touch(&crate::go_limit::GO_LIMIT);
        }
        if s.kernel.slots.try_untracked(&crate::free_limit::FREE_LIMIT).is_some_and(|f| f.any()) {
            s.kernel.slots.touch(&crate::free_limit::FREE_LIMIT);
        }
    }

    pub(super) fn is_slot_stale(st: &ComposerGuardsSplit) -> bool {
        matches!(st.phase, LoadPhase::Failed { stale: true }) || slot_failed_stale(&st.slot) == Some(true)
    }

    fn has_lazy_retry_surface(lazy: &State) -> bool {
        lazy.pending_go.as_ref().is_some_and(|p| p.always_shows_tray)
            || !lazy.pending_location.is_empty()
    }

    pub(super) fn restore_phase_if_idle(st: &mut ComposerGuardsSplit) {
        if st.lazy.has_replayable_pending() || compaction::has_request() { return; }
        st.lazy.explicit_request = false;
        let prev = st.phase;
        if matches!(st.phase, LoadPhase::Failed { stale: false }) {
            st.phase = LoadPhase::Idle;
        } else if st.phase.is_requested() && !st.slot.is_loading() && !st.slot.is_waiting_retry() {
            st.phase = slot_failed_stale(&st.slot).map_or(LoadPhase::Idle, |stale| LoadPhase::Failed { stale });
        }
        if st.phase != prev { set_load_state(turn_notices_state(st)); }
    }

    fn drive_requested(st: &mut ComposerGuardsSplit, tx: &mut Tx) -> bool {
        let LoadPhase::Requested { retry } = st.phase else { return false };
        if st.slot.is_idle() {
            st.phase = LoadPhase::Requested { retry: false };
            return st.slot.load(tx);
        }
        if retry && slot_failed_stale(&st.slot) == Some(false) {
            st.phase = LoadPhase::Requested { retry: false };
            return st.slot.retry(tx);
        }
        false
    }

    pub(super) fn mark_stale(st: &mut ComposerGuardsSplit) -> (bool, TouchMask) {
        let was_stale = matches!(st.phase, LoadPhase::Failed { stale: true });
        st.phase = LoadPhase::Failed { stale: true };
        set_load_state(TurnNoticesLoadState::Failed { stale: true });
        st.lazy.explicit_request = false;
        st.lazy.wake_gate.disarm();
        let had_recover = !st.lazy.pending_recover.is_empty();
        st.lazy.pending_recover.clear();
        let had_location = !st.lazy.pending_location.is_empty();
        st.lazy.pending_location.clear();
        let had_dl = st.lazy.pending_deep_link.take().is_some();
        let mut touches = TouchMask::default();
        if let Some(go) = st.lazy.pending_go.take() {
            touches.go = true;
            st.lazy.stale_go = go.into_stale();
        }
        let changed = !was_stale || had_recover || had_location || had_dl || touches.go;
        (changed, touches)
    }

    fn compute_prune(s: &App, st: &ComposerGuardsSplit) -> PrunePlan {
        PrunePlan {
            invalid_recover: st.lazy.pending_recover.iter().map(|i| !i.is_valid(s)).collect(),
            invalid_location: st.lazy.pending_location.iter().map(|i| !i.is_valid(s)).collect(),
            drop_deep_link: st.lazy.pending_deep_link.as_ref().is_some_and(|i| !i.is_valid(s)),
            drop_go: st.lazy.pending_go.as_ref().is_some_and(|i| !i.is_valid(s, false)),
            drop_stale_go: st.lazy.stale_go.as_ref().is_some_and(|i| !i.is_valid(s, false)),
        }
    }

    fn retain_by_invalid<T>(queue: &mut VecDeque<T>, invalid: &[bool]) -> bool {
        if !invalid.iter().any(|&b| b) { return false; }
        let mut it = invalid.iter().copied();
        let before = queue.len();
        queue.retain(|_| !it.next().unwrap_or(false));
        queue.len() != before
    }

    fn apply_prune(st: &mut ComposerGuardsSplit, plan: &PrunePlan) -> (bool, TouchMask) {
        let mut changed = retain_by_invalid(&mut st.lazy.pending_recover, &plan.invalid_recover);
        changed |= retain_by_invalid(&mut st.lazy.pending_location, &plan.invalid_location);
        let mut touches = TouchMask::default();
        if plan.drop_deep_link { changed |= st.lazy.pending_deep_link.take().is_some(); }
        if plan.drop_go && st.lazy.pending_go.take().is_some() { changed = true; touches.go = true; }
        if plan.drop_stale_go && st.lazy.stale_go.take().is_some() { changed = true; touches.go = true; }
        if changed { restore_phase_if_idle(st); }
        (changed, touches)
    }

    #[derive(Clone, Copy, Default)]
    struct Eligibility {
        location: bool,
        deep_link: bool,
    }

    impl Eligibility {
        fn capture(s: &App) -> Self {
            Self {
                location: surface_is_clear(s),
                deep_link: deep_link_surface_is_clear(s),
            }
        }
    }

    /// Pops only the single highest-priority eligible replay item; lower-priority items and items
    /// temporarily gated by Settings, a permission/question dock, or a popup/overlay stay queued.
    fn pop_next_eligible(lazy: &mut State, elig: Eligibility, touches: &mut TouchMask) -> Option<ReplayBatch> {
        if let Some(item) = lazy.pending_recover.pop_front() { return Some(ReplayBatch::LocationRecover(item)); }
        if elig.location && let Some(item) = lazy.pending_location.pop_front() { return Some(ReplayBatch::LocationAction(item)); }
        if elig.deep_link && let Some(item) = lazy.pending_deep_link.take() { return Some(ReplayBatch::DeepLinkDrain(item)); }
        if let Some(item) = lazy.pending_go.take() { touches.go = true; return Some(ReplayBatch::GoFailure(item)); }
        None
    }

    fn has_eligible_pending(s: &App, st: &ComposerGuardsSplit, elig: Eligibility) -> bool {
        st.lazy.pending_recover.iter().any(|i| i.is_valid(s))
            || st.lazy.pending_go.as_ref().is_some_and(|i| i.is_valid(s, false))
            || (elig.deep_link && st.lazy.pending_deep_link.as_ref().is_some_and(|i| i.is_valid(s)))
            || (elig.location && st.lazy.pending_location.iter().any(|i| i.is_valid(s)))
    }

    fn schedule_if_eligible(s: &App) {
        let eligible = s.kernel.slots.try_untracked(&COMPOSER_GUARDS_SPLIT).is_some_and(|st| {
            st.phase == LoadPhase::Initialized
                && st.slot.value().is_some()
                && st.lazy.has_replayable_pending()
                && has_eligible_pending(s, st, Eligibility::capture(s))
        });
        if eligible { schedule_poll_now(s); }
    }

    #[inline]
    pub(crate) fn ready_tracked(s: &App) -> Option<ComposerGuardsModule> {
        let st = s.kernel.slots.get(&COMPOSER_GUARDS_SPLIT);
        (st.phase == LoadPhase::Initialized).then(|| st.slot.value().copied()).flatten()
    }

    pub(super) fn setup_waker(s: &mut App) {
        let schedule = build_poll_waker(s, poll);
        NOTICES_HOST.with(|c| *c.borrow_mut() = NoticesHost::Open(Arc::clone(&schedule)));
        let (pending, notices_state) = {
            let st = s.kernel.slots.get_or_default_mut_untracked(&COMPOSER_GUARDS_SPLIT);
            st.lazy.schedule_poll = Some(Arc::clone(&schedule));
            st.slot.set_waker(Arc::clone(&schedule));
            let pending = st.phase != LoadPhase::Initialized && (st.phase.is_requested() || st.slot.is_loading() || st.slot.is_waiting_retry() || st.slot.value().is_some() || slot_failed_stale(&st.slot).is_some());
            (pending, turn_notices_state(st))
        };
        compaction::register_host(wake_turn_notices, |h| reload_or_toast(h, TURN_NOTICES_SURFACE));
        if notices_state != TurnNoticesLoadState::Idle { set_load_state(notices_state); }
        if notices_state == TurnNoticesLoadState::Ready {
            if compaction::has_request() { drop(compaction::take_requests()); }
        } else if pending || compaction::has_request() { schedule(); }
    }

    fn ensure_waker(s: &mut App) {
        if notices_closed() || rune::Tracked::untracked(&s.waker).is_none() { return; }
        if s.kernel.slots.try_untracked(&COMPOSER_GUARDS_SPLIT).is_none_or(|st| st.lazy.schedule_poll.is_none()) { setup_waker(s); }
    }

    pub(super) fn on_close(s: &mut App) {
        NOTICES_HOST.with(|c| *c.borrow_mut() = NoticesHost::Closed);
        drop(compaction::take_requests());
        if s.kernel.slots.try_get_mut_untracked(&COMPOSER_GUARDS_SPLIT).is_some_and(|st| {
            st.lazy.wake_gate.disarm(); st.slot.clear_waker(); st.lazy.schedule_poll = None;
            st.phase != LoadPhase::Initialized && !is_slot_stale(st)
        }) {
            drop(compaction::take_any_rendered());
            set_load_state(TurnNoticesLoadState::Idle);
        }
    }

    pub(super) fn schedule_poll_now(s: &App) {
        if let Some(schedule) = s.kernel.slots.try_untracked(&COMPOSER_GUARDS_SPLIT).and_then(|st| st.lazy.schedule_poll.clone()) {
            schedule();
        } else if !notices_closed() {
            s.later(Box::new(|app: &mut App, tx: &mut Tx| { let _polled = poll(app, tx); }));
        }
    }

    fn sync_wake_timer(s: &App, now: f64) {
        let Some(st) = s.kernel.slots.try_untracked(&COMPOSER_GUARDS_SPLIT) else { return };
        let Some(due) = st.slot.next_wake_at().filter(|d| d.is_finite()) else {
            st.lazy.wake_gate.disarm();
            return;
        };
        if let Some(schedule) = st.lazy.schedule_poll.clone() {
            arm_wake_timer(&st.lazy.wake_gate, schedule, due, now);
        }
    }

    pub(super) fn request_load(s: &mut App, explicit: bool, mut tx: Option<&mut Tx>) {
        if ready_module(s).is_some() { return; }
        ensure_waker(s);
        let can_retry_headless = !explicit
            && s.kernel.slots.try_untracked(&COMPOSER_GUARDS_SPLIT).is_some_and(|st| {
                matches!(st.phase, LoadPhase::Failed { stale: false })
                    && !has_lazy_retry_surface(&st.lazy)
                    && st.lazy.pending_go.as_ref().is_some_and(|p| !p.always_shows_tray)
            })
            && !has_external_retry_surface(s)
            && !bg_caller_active(s);
        let (changed, settled, became_stale, touches, free_ui, notices_state) = {
            let st = s.kernel.slots.get_or_default_mut_untracked(&COMPOSER_GUARDS_SPLIT);
            let (mut changed, mut became_stale, mut touches) = (false, false, TouchMask::default());
            if is_slot_stale(st) {
                if explicit {
                    let (stale_changed, stale_touches) = mark_stale(st);
                    became_stale = stale_changed;
                    changed |= stale_changed;
                    touches.go |= stale_touches.go;
                }
            } else {
                changed |= begin_request(st, explicit, can_retry_headless);
                if let Some(tx_ref) = tx.as_deref_mut() {
                    changed |= drive_requested(st, tx_ref);
                }
            }
            (changed, st.slot.value().is_some() || st.slot.is_failed(), became_stale, touches, free_limit_ui_from_slot(st), turn_notices_state(st))
        };
        set_load_state(notices_state);
        if changed {
            s.kernel.slots.touch(&COMPOSER_GUARDS_SPLIT);
            set_free_limit_ui(free_ui);
            touch_active_guard_slots(s, touches);
        }
        if became_stale { toast_load_failure(s, SURFACE_NAME, true); return; }
        if let Some(tx_ref) = tx {
            if settled {
                let _polled = poll(s, tx_ref);
            } else {
                sync_wake_timer(s, tx_ref.clock());
                if changed { wake_app(s); }
            }
        } else if changed || settled {
            schedule_poll_now(s);
            wake_app(s);
        }
    }

    pub(crate) fn request_background_load(s: &mut App, tx: &mut Tx) {
        request_load(s, false, Some(tx));
    }

    pub(crate) fn maybe_schedule_background_load(s: &App) {
        let should = s.kernel.slots.try_untracked(&COMPOSER_GUARDS_SPLIT).is_none_or(|st| {
            st.phase == LoadPhase::Idle
                && (st.slot.is_idle() || slot_failed_stale(&st.slot) == Some(false))
        });
        if should {
            s.later(Box::new(|app: &mut App, tx: &mut Tx| request_load(app, false, Some(tx))));
        }
    }

    pub(super) fn retry_load(s: &mut App, tx: &mut Tx) {
        request_load(s, true, Some(tx));
    }

    /// True when an active guard slot outside `st.lazy` exposes a visible Retry control.
    fn has_external_retry_surface(s: &App) -> bool {
        let _paused = rune::tracked::Paused::new();
        let go_shown = match &*s.route {
            crate::Route::Session { id, .. } => crate::go_limit::shown_for(s, id),
            crate::Route::Draft(_) | crate::Route::Home | crate::Route::Automations => false,
        };
        let free_shown = s.kernel.slots.try_untracked(&crate::free_limit::FREE_LIMIT).is_some()
            && crate::free_limit::shown(s);
        crate::location_missing::replaces_composer(s)
            || go_shown
            || free_shown
            || crate::deep_links::asking(s)
    }

    /// True when a per-tick background caller would immediately re-request a load if `phase`
    /// returned to `Idle` while the slot is still transiently failed.
    fn bg_caller_active(s: &App) -> bool {
        let _paused = rune::tracked::Paused::new();
        super::super::has_card_or_running(s)
            || super::super::is_missing_ignoring_dock(s)
            || s.services.deep_links.has_waiting_or_prompt()
    }

    /// Keeps queued recovery, picker/worktree actions, and retry-visible Go refusals across
    /// transient failures; drops a standalone conditional Go refusal when no visible Retry control
    /// exists and returns `phase` to `Idle` once no replayable work or background caller remains.
    fn clear_headless_failed(st: &mut ComposerGuardsSplit, external_retry: bool, bg_active: bool) -> bool {
        let has_retry_ui = external_retry || has_lazy_retry_surface(&st.lazy);
        let dropped_go = !has_retry_ui
            && st.lazy.pending_go.as_ref().is_some_and(|p| !p.always_shows_tray)
            && st.lazy.pending_go.take().is_some();
        st.phase = if !has_retry_ui && !bg_active && !st.lazy.has_replayable_pending() {
            LoadPhase::Idle
        } else {
            LoadPhase::Failed { stale: false }
        };
        dropped_go
    }

    fn step_slot(s: &mut App, plan: &PrunePlan, elig: Eligibility, notices_req: (bool, bool), tx: &mut Tx) -> PollStep {
        let check_retry_ui = s.kernel.slots.try_untracked(&COMPOSER_GUARDS_SPLIT).is_some_and(|st| {
            st.phase != LoadPhase::Initialized
                && (plan.any()
                    || st.lazy.pending_go.as_ref().is_some_and(|p| !p.always_shows_tray)
                    || !st.lazy.has_replayable_pending())
        });
        let external_retry = check_retry_ui && has_external_retry_surface(s);
        let bg_active = check_retry_ui && bg_caller_active(s);
        let st = s.kernel.slots.get_or_default_mut_untracked(&COMPOSER_GUARDS_SPLIT);
        let (mut changed, mut touches) = apply_prune(st, plan);
        if (notices_req.0 || notices_req.1) && !is_slot_stale(st) {
            changed |= begin_request(st, notices_req.1, false);
        }
        changed |= drive_requested(st, tx);
        if st.phase != LoadPhase::Initialized {
            changed |= st.slot.poll(tx);
        }
        if let Some(module) = st.slot.value().copied() {
            let became_ready = st.phase != LoadPhase::Initialized;
            if became_ready {
                st.phase = LoadPhase::Initialized;
                st.lazy.explicit_request = false;
                st.lazy.failure_toast_shown = false;
                st.lazy.wake_gate.disarm();
                if st.lazy.stale_go.take().is_some() { touches.go = true; }
            }
            let batch = pop_next_eligible(&mut st.lazy, elig, &mut touches);
            changed |= became_ready || batch.is_some();
            return PollStep { changed, touches, outcome: Outcome::Ready { became_ready }, module: Some(module), batch, free_ui: free_limit_ui_from_slot(st), notices_state: turn_notices_state(st) };
        }
        if let Some(stale) = slot_failed_stale(&st.slot) {
            st.lazy.wake_gate.disarm();
            let had_valid = st.lazy.has_replayable_pending();
            let transitioned = !matches!(st.phase, LoadPhase::Failed { stale: prev } if prev == stale);
            let show_toast = transitioned && had_valid && st.lazy.explicit_request && !st.lazy.failure_toast_shown;
            let cleared = if stale {
                let (stale_changed, stale_touches) = mark_stale(st);
                touches.go |= stale_touches.go;
                stale_changed
            } else {
                clear_headless_failed(st, external_retry, bg_active)
            };
            st.lazy.explicit_request = false;
            if transitioned { st.lazy.failure_toast_shown |= show_toast; }
            return PollStep { changed: changed || cleared || transitioned, touches, outcome: Outcome::Failed { stale, show_toast }, module: None, batch: None, free_ui: free_limit_ui_from_slot(st), notices_state: turn_notices_state(st) };
        }
        let loading = st.slot.is_loading() || st.slot.is_waiting_retry() || st.slot.next_wake_at().is_some();
        PollStep { changed, touches, outcome: Outcome::Pending { loading }, module: None, batch: None, free_ui: free_limit_ui_from_slot(st), notices_state: turn_notices_state(st) }
    }

    pub(crate) fn poll(s: &mut App, tx: &mut Tx) -> bool {
        let notices_req = if compaction::has_request() { let r = compaction::take_requests(); if notices_closed() { (false, false) } else { r } } else { (false, false) };
        let has_notices_req = notices_req.0 || notices_req.1;
        let (needs_step, plan, elig) = match s.kernel.slots.try_untracked(&COMPOSER_GUARDS_SPLIT) {
            Some(st) => {
                let has_pending = st.lazy.has_any_pending();
                let plan = if has_pending { compute_prune(s, st) } else { PrunePlan::default() };
                let elig = if has_pending { Eligibility::capture(s) } else { Eligibility::default() };
                let needs_step = (has_notices_req && st.phase != LoadPhase::Initialized)
                    || st.phase.is_requested() || st.slot.is_loading() || st.slot.is_waiting_retry()
                    || (st.phase != LoadPhase::Initialized && st.slot.value().is_some())
                    || (st.phase == LoadPhase::Initialized && has_eligible_pending(s, st, elig));
                (needs_step, plan, elig)
            }
            None if has_notices_req => (true, PrunePlan::default(), Eligibility::default()),
            None => return false,
        };
        if !needs_step {
            let mut changed = false;
            let mut touches = TouchMask::default();
            if plan.any()
                && let Some((pruned, prune_touches)) = s
                    .kernel
                    .slots
                    .try_get_mut_untracked(&COMPOSER_GUARDS_SPLIT)
                    .map(|st| apply_prune(st, &plan))
            {
                changed |= pruned;
                touches = prune_touches;
            }
            let check_headless = s.kernel.slots.try_untracked(&COMPOSER_GUARDS_SPLIT).is_some_and(|st| {
                matches!(st.phase, LoadPhase::Failed { stale: false })
                    && !has_lazy_retry_surface(&st.lazy)
                    && (st.lazy.pending_go.as_ref().is_some_and(|p| !p.always_shows_tray)
                        || !st.lazy.has_replayable_pending())
            });
            if check_headless
                && !has_external_retry_surface(s)
                && !bg_caller_active(s)
                && let Some(dropped_go) = s
                    .kernel
                    .slots
                    .try_get_mut_untracked(&COMPOSER_GUARDS_SPLIT)
                    .map(|st| clear_headless_failed(st, false, false))
            {
                changed |= dropped_go;
            }
            if changed {
                s.kernel.slots.touch(&COMPOSER_GUARDS_SPLIT);
                touches.apply(s);
            }
            return changed;
        }
        ensure_waker(s);
        let step = step_slot(s, &plan, elig, notices_req, tx);
        set_free_limit_ui(step.free_ui);
        set_load_state(step.notices_state);
        if step.changed {
            s.kernel.slots.touch(&COMPOSER_GUARDS_SPLIT);
            touch_active_guard_slots(s, step.touches);
        }
        match step.outcome {
            Outcome::Pending { loading } => {
                if loading { sync_wake_timer(s, tx.clock()); }
                if step.changed || has_notices_req { wake_app(s); }
                step.changed
            }
            Outcome::Failed { stale, show_toast } => {
                if show_toast { toast_load_failure(s, SURFACE_NAME, stale); }
                if step.changed || has_notices_req { wake_app(s); }
                step.changed
            }
            Outcome::Ready { became_ready } => {
                let Some(module) = step.module else { return step.changed };
                let mut replayed = false;
                if became_ready {
                    if compaction::has_request() { drop(compaction::take_requests()); }
                    if compaction::take_any_rendered() { invalidate_instant(tx); wake_app(s); }
                    if s.kernel.slots.try_untracked(&LOCATION_MISSING).is_some_and(|st| st.is_active()) {
                        let now = *s.clock;
                        replayed |= (module.location_poll_card)(s, now, tx);
                    }
                    if crate::deep_links::asking(s) { wake_app(s); }
                }
                if let Some(batch) = step.batch {
                    replayed |= execute_batch(s, module, batch, tx);
                }
                schedule_if_eligible(s);
                step.changed || became_ready || replayed
            }
        }
    }
}
