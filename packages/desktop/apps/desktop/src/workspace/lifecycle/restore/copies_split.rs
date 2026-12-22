//! Lazy WebAssembly code-splitting boundary (`#[rune::split("restore_copies")]`) for
//! `opencode-feature-restore`'s offline transcript cache (`copies.rs`) and 10 s debounced draft
//! undo-history persistence (`undo.rs`).
//!
//! Hosted via `#[path = "copies_split.rs"]` from `workspace/lifecycle/restore/split.rs` so
//! `restore.rs` stays untouched. Per-window slot state ([`CopiesSlot`]) lives inline inside
//! `RestoreSnapshotsSplit` and reuses `RESTORE_SNAPSHOTS_WAKE_KEY` strictly after
//! `restore_snapshots` reaches `LoadPhase::Initialized` (`0` new `App` fields, `0` new `Slot`
//! statics, `0` new eager `KernelBuilder::register_slot` calls, `0` new explicit `WakeKey`
//! constants; note `SplitSlot::new` still executes `mint_wake_key()` before `.with_wake_key`
//! overwrites it). Unsplit `wasm32` installs both `CopiesCoreOps` and hooks synchronously via
//! [`install_eager`] before Frame 0.

// `deny` instead of `forbid`: `#[rune::split]` expands `#[allow(unsafe_code)]` with
// `#[unsafe(link_section)]` / `extern "C"` under `all(target_arch = "wasm32", rune_wasm_split)`.
#![deny(unsafe_code)]

#[cfg(all(target_arch = "wasm32", not(rune_wasm_split)))]
#[inline]
pub(super) fn install_eager() {
    use opencode_feature_restore::copies_bridge;

    copies_bridge::install_core_for::<crate::App>();
    copies_bridge::install_for::<crate::App>();
}

#[cfg(all(target_arch = "wasm32", rune_wasm_split))]
pub(super) use imp::{
    CopiesSlot, has_request, is_ready, mark_open, needs_poll, on_close, on_flush_hide,
    on_visibility, poll_if_needed, resume_if_visible,
};

#[cfg(all(target_arch = "wasm32", rune_wasm_split))]
mod imp {
    use std::cell::Cell;
    use std::sync::Arc;

    use opencode_feature_restore::copies_bridge::{self, LoadState, PendingCopiesWork};
    use opencode_kit::servers::ServerKey;
    use rune::split::{SplitSlot, slot};
    use rune::tracked::Paused;
    use rune::{Tracked, Tx, Waker};

    use super::super::lazy::{
        RESTORE_SNAPSHOTS_WAKE_KEY, clear_host_wake, copies_state_mut, copies_state_ref,
        get_or_build_wake, is_snapshots_ready, replay_preview_side, replay_save_departed,
        wake_host_poll,
    };
    use super::super::{RESTORE, SIDE_PERSIST};
    use crate::servers::runtime::{same_peer_key, with_server_no_snap};
    use crate::surfaces::split::{LoadPhase, WakeGate, arm_deadline, slot_failed_stale, wake_app};
    use crate::{App, Route};

    /// Upper bound on FIFO drain passes on settlement to guard against pathological re-entrancy.
    const MAX_DRAIN_PASSES: usize = 4;

    thread_local! {
        static CANCEL_WAKE_PENDING: Cell<bool> = const { Cell::new(false) };
    }

    #[derive(Clone, Copy)]
    struct CopiesModule(fn());

    mod loader {
        use opencode_feature_restore::copies_bridge;

        use super::CopiesModule;
        use crate::App;

        #[inline(never)]
        fn install() {
            copies_bridge::install_for::<App>();
        }

        #[rune::split("restore_copies")]
        pub(super) async fn load_restore_copies() -> CopiesModule {
            CopiesModule(install)
        }
    }

    struct CopiesDriver {
        slot: SplitSlot<CopiesModule>,
        phase: LoadPhase,
        schedule_poll: Option<Waker>,
        wake_gate: Arc<WakeGate>,
        stale_waker_set: bool,
        wake_armed: bool,
    }

    impl CopiesDriver {
        fn new() -> Self {
            Self {
                slot: slot(loader::load_restore_copies).with_wake_key(RESTORE_SNAPSHOTS_WAKE_KEY),
                phase: LoadPhase::Idle,
                schedule_poll: None,
                wake_gate: Arc::default(),
                stale_waker_set: false,
                wake_armed: false,
            }
        }
    }

    impl Drop for CopiesDriver {
        fn drop(&mut self) {
            self.wake_gate.disarm();
            self.wake_armed = false;
            self.slot.clear_waker();
            self.schedule_poll = None;
        }
    }

    /// Lazy per-window driver embedded on `RestoreSnapshotsSplit` (`None` until first demand).
    #[derive(Default)]
    pub(in super::super) struct CopiesSlot {
        inner: Option<CopiesDriver>,
    }

    #[derive(Clone, Copy)]
    enum Outcome {
        Pending,
        Failed { stale: bool },
        Ready(CopiesModule),
    }

    #[inline] pub(in super::super) fn is_ready() -> bool { copies_bridge::is_ready() }
    #[inline] pub(in super::super) fn needs_poll() -> bool { copies_bridge::needs_poll() }
    #[inline] pub(in super::super) fn has_request() -> bool { copies_bridge::has_request() }
    #[inline] pub(in super::super) fn mark_open() { copies_bridge::mark_open(); }

    fn is_due(due: Option<f64>, now: f64) -> bool {
        due.is_none_or(|d| !d.is_finite() || (now.is_finite() && now >= d))
    }

    fn next_wake(st: &CopiesDriver) -> Option<f64> {
        let waiting = st.slot.is_waiting_retry();
        ((st.slot.is_loading() && !waiting) || (st.phase.is_requested() && waiting))
            .then(|| st.slot.next_wake_at())
            .flatten()
    }

    fn sync_wake(s: &mut App, tx: &mut Tx, due: Option<f64>) {
        let now = tx.clock();
        let valid = due.filter(|d| d.is_finite());
        if let Some(st) = copies_state_mut(s).and_then(|c| c.inner.as_mut()) {
            match st.schedule_poll.as_ref() {
                Some(schedule) => arm_deadline(&st.wake_gate, schedule, valid, now),
                None => st.wake_gate.disarm(),
            }
            st.wake_armed = valid.is_some();
        }
        match valid {
            Some(d) => tx.wake_at_key(RESTORE_SNAPSHOTS_WAKE_KEY, d),
            None => tx.cancel_wake(RESTORE_SNAPSHOTS_WAKE_KEY),
        }
    }

    fn ensure_waker(s: &mut App) {
        copies_bridge::register_host(wake_host_poll);
        let (needs_poll, needs_stale) = copies_state_ref(s)
            .and_then(|c| c.inner.as_ref())
            .map_or((true, true), |st| (st.schedule_poll.is_none(), !st.stale_waker_set));
        if !needs_poll && !needs_stale { return; }
        let set_stale = needs_stale && Tracked::untracked(&s.waker).clone().is_some_and(|w| {
            rune::split::set_stale_build_waker(w);
            true
        });
        // Bind `schedule` before taking `&mut App` for `copies_state_mut` (avoids `E0502`).
        let schedule = needs_poll.then(|| get_or_build_wake(s));
        let Some(wrap) = copies_state_mut(s) else { return };
        let st = wrap.inner.get_or_insert_with(CopiesDriver::new);
        if set_stale { st.stale_waker_set = true; }
        if let Some(schedule) = schedule {
            st.schedule_poll = Some(Arc::clone(&schedule));
            st.slot.set_waker(schedule);
        }
    }

    fn step_slot(s: &mut App, load_req: bool, now: f64, tx: &mut Tx) -> Outcome {
        let Some(wrap) = copies_state_mut(s) else { return Outcome::Pending };
        let st = wrap.inner.get_or_insert_with(CopiesDriver::new);
        let failed_stale = slot_failed_stale(&st.slot);
        if matches!(st.phase, LoadPhase::Failed { stale: true }) || failed_stale == Some(true) {
            st.phase = LoadPhase::Failed { stale: true };
            st.wake_gate.disarm();
            st.slot.clear_waker();
            st.schedule_poll = None;
            copies_bridge::set_failed(true, now);
            return Outcome::Failed { stale: true };
        }
        if load_req {
            if st.phase == LoadPhase::Idle {
                st.phase = LoadPhase::Requested { retry: false };
                copies_bridge::set_state(LoadState::Loading);
            } else if matches!(st.phase, LoadPhase::Failed { stale: false }) {
                st.wake_gate.disarm();
                st.phase = LoadPhase::Requested { retry: true };
                copies_bridge::set_state(LoadState::Loading);
            }
        }
        let waiting = st.slot.is_waiting_retry();
        let drove = match (st.phase, waiting) {
            (LoadPhase::Requested { .. }, false) if st.slot.is_idle() => {
                st.phase = LoadPhase::Requested { retry: false };
                st.slot.load(tx)
            }
            (LoadPhase::Requested { retry: true }, false) if failed_stale == Some(false) => {
                st.phase = LoadPhase::Requested { retry: false };
                st.slot.retry(tx)
            }
            _ => false,
        };
        let backoff_due = st.phase.is_requested() && st.slot.is_waiting_retry() && is_due(st.slot.next_wake_at(), now);
        if !drove && ((st.slot.is_loading() && !waiting) || backoff_due || st.slot.value().is_some()) {
            let _polled = st.slot.poll(tx);
        }
        if let Some(module) = st.slot.value().copied() { return Outcome::Ready(module); }
        if let Some(stale) = slot_failed_stale(&st.slot) {
            st.phase = LoadPhase::Failed { stale };
            st.wake_gate.disarm();
            if stale {
                st.slot.clear_waker();
                st.schedule_poll = None;
            }
            copies_bridge::set_failed(stale, now);
            return Outcome::Failed { stale };
        }
        Outcome::Pending
    }

    fn matches_window(s: &App, window: &str) -> bool {
        Tracked::untracked(&s.window).id == window
    }

    fn has_open_session_tab(s: &App, server: &ServerKey, id: &str) -> bool {
        Tracked::untracked(&s.tabs).iter().any(|t| !t.is_draft() && t.id == id && same_peer_key(&t.server, server))
    }

    fn is_routed_session(s: &App, server: &ServerKey, id: &str) -> bool {
        matches!(Tracked::untracked(&s.route), Route::Session { server: rs, id: ri } if ri == id && same_peer_key(rs, server))
    }

    fn matches_shown_tab(s: &App, tab_encoded: &str) -> bool {
        s.kernel.slots.try_untracked(&RESTORE)
            .is_some_and(|r| copies_bridge::shown_tab_matches(r, s.checkout.active_untracked(), tab_encoded))
    }

    fn clear_preview_stamps(s: &App) {
        if let Some(r) = s.kernel.slots.try_untracked(&RESTORE) { copies_bridge::clear_preview_poll_stamp(r); }
        if let Some(cache) = s.kernel.slots.try_untracked(&SIDE_PERSIST) { cache.clean_tick.set(None); }
    }

    fn replay_departed_if_live(s: &mut App, server: &ServerKey, id: &str) {
        let is_live = |app: &App| {
            Tracked::untracked(&app.transcripts).contains_key(id)
                && (app.session_untracked(id).is_some() || has_open_session_tab(app, server, id))
        };
        if same_peer_key(server, s.checkout.active_untracked()) {
            if is_live(s) { replay_save_departed(s, server, id); }
            return;
        }
        let _ran = with_server_no_snap(s, server, |app| {
            if is_live(app) { replay_save_departed(app, server, id); }
        });
    }

    fn drain_pending(s: &mut App, tx: &mut Tx) -> bool {
        let mut changed = false;
        for _ in 0..MAX_DRAIN_PASSES {
            let mut batch = copies_bridge::take_pending();
            if batch.is_empty() { break; }
            let mut had_copy_work = false;
            let mut last_undo_tab: Option<String> = None;
            while let Some(item) = batch.pop_front() {
                match item {
                    PendingCopiesWork::ForgetUndo { window, tab, tab_encoded } => {
                        if !matches_window(s, &window) { continue; }
                        if last_undo_tab.as_deref() == Some(tab_encoded.as_str()) { last_undo_tab = None; }
                        copies_bridge::forget_undo_any(s, &tab);
                    }
                    PendingCopiesWork::AskCopy { window, server, id } => {
                        if !s.persists() || !matches_window(s, &window) { continue; }
                        if same_peer_key(&server, s.checkout.active_untracked())
                            && !Tracked::untracked(&s.transcripts).contains_key(&id)
                            && (is_routed_session(s, &server, &id) || has_open_session_tab(s, &server, &id))
                        {
                            copies_bridge::ask_copy_any(s, &server, &id);
                            had_copy_work = true;
                        }
                    }
                    PendingCopiesWork::CopyDue { window, server, id } => {
                        if !s.persists() || !matches_window(s, &window) { continue; }
                        clear_preview_stamps(s);
                        if is_routed_session(s, &server, &id) {
                            replay_preview_side(s, false);
                        } else {
                            replay_departed_if_live(s, &server, &id);
                        }
                        had_copy_work = true;
                    }
                    PendingCopiesWork::ArmUndoSettle { window, tab_encoded, key, settle, .. }
                    | PendingCopiesWork::PollUndo { window, tab_encoded, key, settle, .. } => {
                        if !s.persists() || !matches_window(s, &window) || !matches_shown_tab(s, &tab_encoded) { continue; }
                        if last_undo_tab.as_deref() == Some(tab_encoded.as_str()) { continue; }
                        let now = tx.clock();
                        let seed = settle.map(|(version, since)| (key.as_str(), version, since));
                        copies_bridge::poll_undo_any(s, now, tx, seed);
                        last_undo_tab = Some(tab_encoded);
                    }
                }
            }
            if had_copy_work && s.persists() && !Tracked::untracked(&s.window).is_settings() {
                changed |= copies_bridge::poll_copies_any(s, tx);
            }
        }
        changed
    }

    fn drain_cancel_wake(s: &App, tx: &mut Tx) {
        if !CANCEL_WAKE_PENDING.get() || !is_snapshots_ready(s) { return; }
        CANCEL_WAKE_PENDING.set(false);
        if !copies_bridge::needs_poll() { tx.cancel_wake(RESTORE_SNAPSHOTS_WAKE_KEY); }
    }

    fn suspend_unloaded(s: &mut App, tx: Option<&mut Tx>) {
        if copies_bridge::is_ready() { return; }
        if copies_bridge::reset_on_hide() { clear_preview_stamps(s); }
        let mut had_wake = false;
        if let Some(wrap) = copies_state_mut(s) && let Some(st) = wrap.inner.as_mut() {
            had_wake = st.wake_armed || st.slot.is_loading() || st.slot.is_waiting_retry() || st.slot.next_wake_at().is_some();
            let drop_driver = !matches!(st.phase, LoadPhase::Failed { stale: true });
            if drop_driver {
                wrap.inner = None;
            } else {
                st.wake_gate.disarm();
                st.wake_armed = false;
                st.slot.clear_waker();
                st.schedule_poll = None;
            }
        }
        if !had_wake { return; }
        match tx {
            Some(tx) => { CANCEL_WAKE_PENDING.set(false); tx.cancel_wake(RESTORE_SNAPSHOTS_WAKE_KEY); }
            None => CANCEL_WAKE_PENDING.set(true),
        }
    }

    fn lift_suppression(s: &App) {
        if !copies_bridge::is_suppressed() { return; }
        copies_bridge::set_suppressed(false);
        if !copies_bridge::is_ready() { clear_preview_stamps(s); }
    }

    /// Handles window visibility transitions (suppressing unloaded fetches while hidden and
    /// resuming cleanly after BFCache restore / unhide).
    pub(in super::super) fn on_visibility(s: &mut App, shown: bool, tx: &mut Tx) {
        if shown {
            lift_suppression(s);
            drain_cancel_wake(s, tx);
            return;
        }
        if is_snapshots_ready(s) && !copies_bridge::is_ready() {
            suspend_unloaded(s, Some(tx));
        } else {
            copies_bridge::set_suppressed(true);
        }
    }

    /// Reversible `pagehide` / hide flush invoked from `split::note_flushed(s, true)`.
    pub(in super::super) fn on_flush_hide(s: &mut App) {
        if copies_bridge::is_ready() { copies_bridge::flush_sync_any(s); return; }
        if is_snapshots_ready(s) { suspend_unloaded(s, None); } else { copies_bridge::set_suppressed(true); }
    }

    /// Clears a deferred wake cancellation and lifts `pagehide` suppression once visible again.
    pub(in super::super) fn resume_if_visible(s: &App, tx: &mut Tx) {
        drain_cancel_wake(s, tx);
        if copies_bridge::is_suppressed() && !rune::quitting() && Tracked::untracked(&s.window).focused {
            lift_suppression(s);
        }
    }

    /// Drives the lazy `restore_copies` slot when `restore_snapshots` is ready and work is pending.
    pub(in super::super) fn poll_if_needed(s: &mut App, tx: &mut Tx) -> bool {
        drain_cancel_wake(s, tx);
        if !copies_bridge::needs_poll() || !is_snapshots_ready(s) || !copies_bridge::has_core_ops() {
            return false;
        }
        let now = tx.clock();
        let load_req = copies_bridge::take_request();
        let (needs_step, needs_waker) = match copies_state_ref(s).and_then(|c| c.inner.as_ref()) {
            None => (load_req, load_req),
            Some(st) => {
                let failed_stale = slot_failed_stale(&st.slot);
                let waiting = st.slot.is_waiting_retry();
                let can_start = !st.slot.is_loading() && !waiting && (st.slot.is_idle() || failed_stale == Some(false));
                let step = (load_req && can_start)
                    || (st.phase.is_requested() && can_start)
                    || (st.slot.is_loading() && !waiting)
                    || (waiting && is_due(st.slot.next_wake_at(), now))
                    || failed_stale.is_some()
                    || st.slot.value().is_some();
                (step, st.schedule_poll.is_none() || !st.stale_waker_set)
            }
        };
        if !needs_step {
            let due = copies_state_ref(s).and_then(|c| c.inner.as_ref()).and_then(next_wake);
            sync_wake(s, tx, due);
            return false;
        }
        if needs_waker { ensure_waker(s); }
        match step_slot(s, load_req, now, tx) {
            Outcome::Ready(module) => {
                if !copies_bridge::has_core_ops() { sync_wake(s, tx, None); return false; }
                (module.0)();
                if !copies_bridge::is_ready() { sync_wake(s, tx, None); return false; }
                if let Some(st) = copies_state_mut(s).and_then(|c| c.inner.as_mut()) {
                    st.phase = LoadPhase::Initialized;
                    st.wake_gate.disarm();
                    st.slot.clear_waker();
                    st.schedule_poll = None;
                }
                copies_bridge::promote_unloaded_undo();
                copies_bridge::set_state(LoadState::Ready);
                sync_wake(s, tx, None);
                clear_host_wake();
                let changed = drain_pending(s, tx);
                if changed { wake_app(s); }
                changed
            }
            Outcome::Failed { stale } => {
                sync_wake(s, tx, None);
                if stale { clear_host_wake(); }
                false
            }
            Outcome::Pending => {
                let due = copies_state_ref(s).and_then(|c| c.inner.as_ref()).and_then(next_wake);
                sync_wake(s, tx, due);
                false
            }
        }
    }

    /// Disarms the waiter and clears unsettled pending state on close/quit without hanging.
    pub(in super::super) fn on_close(s: &mut App) {
        let was_ready = copies_bridge::is_ready();
        CANCEL_WAKE_PENDING.set(false);
        copies_bridge::reset_on_close();
        clear_host_wake();
        let mut had_wake = false;
        if let Some(wrap) = copies_state_mut(s) && let Some(st) = wrap.inner.as_mut() {
            had_wake = st.wake_armed || st.slot.is_loading() || st.slot.is_waiting_retry() || st.slot.next_wake_at().is_some();
            st.wake_gate.disarm();
            st.wake_armed = false;
            st.slot.clear_waker();
            st.schedule_poll = None;
            let drop_driver = !was_ready && !matches!(st.phase, LoadPhase::Failed { stale: true });
            if drop_driver { wrap.inner = None; }
        }
        if !was_ready && had_wake {
            let _paused = Paused::new();
            s.later(Box::new(|_, tx| {
                if !copies_bridge::needs_poll() { tx.cancel_wake(RESTORE_SNAPSHOTS_WAKE_KEY); }
            }));
        }
    }
}
