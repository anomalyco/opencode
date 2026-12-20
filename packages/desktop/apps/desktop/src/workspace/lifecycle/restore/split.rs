//! Lazy WebAssembly code-splitting boundary (`#[rune::split("restore_snapshots")]`) for
//! `opencode-feature-restore`'s offline transcript copies (`copies.rs`), binary session preview
//! encoder (`preview.rs`, `preview/previews.rs`), and debounced draft undo history (`undo.rs`),
//! plus the `App` snapshot-dispatch methods and `restore.persist` tick coordinator.
//!
//! Native desktop and unsplit `wasm32` builds bypass the split slot via [`eager`]. On split
//! `wasm32` (`all(target_arch = "wasm32", rune_wasm_split)`), `RESTORE_SNAPSHOTS_SPLIT` stays
//! unallocated and zero timers are armed while idle; loading starts only on active demand
//! (missing-transcript `ask_copy`, settled preview/copy, stored/edited draft undo history after
//! storage readiness, meaningful timeline-place changes, or `trim_restore`).

// `deny` instead of `forbid`: `#[rune::split]` expands `#[allow(unsafe_code)]` with
// `#[unsafe(link_section)]` / `extern "C"` under `all(target_arch = "wasm32", rune_wasm_split)`.
#![deny(unsafe_code)]

use std::sync::atomic::Ordering;

use opencode_feature_restore::{RestoreHost, persist};
use opencode_kernel::KernelBuilder;
use opencode_storage::FlushReason;
use rune::{Tracked, Tx};

#[cfg(not(all(target_arch = "wasm32", rune_wasm_split)))]
use self::eager as imp;
#[cfg(all(target_arch = "wasm32", rune_wasm_split))]
use self::lazy as imp;
#[cfg(all(target_arch = "wasm32", rune_wasm_split))]
pub use self::lazy::{clear_boot_preview, hydrate_boot_preview, stash_background_boot_previews, trim_restore};
use super::{CleanPersistTick, DeferMode, InPersistTickGuard, RESTORE, SIDE_PERSIST, ScrollDeferEvent, urgent_persist_ver};
use crate::{App, Route};

pub(super) fn register(builder: &mut KernelBuilder<App>) { imp::register(builder); }
pub(super) fn note_flushed(s: &App, force: bool) { imp::note_flushed(s, force); }

/// Scheduled `restore.persist` system body (`stage::PERSIST_FLUSH`).
pub(super) fn poll_persist(s: &mut App, now: f64, tx: &mut Tx) -> bool {
    if !s.persists() { return false; }
    let is_settings = s.window.is_settings();
    let mut changed = s.tell_storage_notice();
    if !is_settings && !s.kernel.slots.untracked(&RESTORE).hydrated() { imp::note_unhydrated(); changed |= s.hydrate_restore(); }
    changed |= crate::crash_notice::poll(s);
    let (cache, r) = (s.kernel.slots.untracked(&SIDE_PERSIST), s.kernel.slots.untracked(&RESTORE));
    let focused = Tracked::untracked(&s.window).focused;
    let blur_flush = !is_settings && cache.prev_focused.replace(focused) && !focused && r.has_pending_draft_debounce();
    let cur_urgent = urgent_persist_ver(s);
    let urgent_changed = cache.last_urgent.get() != Some(cur_urgent);
    if !changed && !blur_flush && !urgent_changed
        && let Some(c) = cache.clean_tick.get()
        && c.is_settings == is_settings && now.is_finite() && now < c.next_due_clock
        && c.tracked_epoch == rune::tracked::current_mutation_epoch() && c.checkout_ver == s.checkout.version()
        && !cache.has_async_work(c.async_outcome_gen) && !cache.hot.is_aborted() && !cache.rest.is_aborted()
        && (is_settings || r.hydrated()) && !persist::has_pending_restore_blobs(r)
    { let _ran = cache.step_scroll_defer(ScrollDeferEvent::Flush { has_tx: true }, Some(tx)); return false; }
    let urgent_pending = urgent_changed || r.has_pending_draft_debounce() || r.has_pending_route_draft_debounce();
    let missing_transcript = !is_settings && matches!(Tracked::untracked(&s.route), Route::Session { id, .. } if !Tracked::untracked(&s.transcripts).contains_key(id));
    let can_defer = !changed && !blur_flush && !rune::quitting() && crate::tick::can_throttle(s)
        && (crate::tick::is_persist_frame_busy() || crate::tick::is_scroll_or_drag_active())
        && (is_settings || r.hydrated()) && !persist::has_pending_restore_blobs(r) && !missing_transcript;
    let mode = if !can_defer {
        DeferMode::None
    } else if urgent_pending {
        DeferMode::Urgent
    } else {
        DeferMode::Normal
    };
    if !cache.step_scroll_defer(ScrollDeferEvent::Poll { now, mode }, Some(tx)) { return false; }
    let outcome_before = cache.async_outcome_gen.load(Ordering::Acquire);
    if blur_flush { s.kernel.slots.untracked(&SIDE_PERSIST).clean_tick.set(None); persist::poll_restore_side(s, false); imp::note_flushed(s, false); }
    { let _guard = InPersistTickGuard::enter(); changed |= imp::poll_persist_tick_side(s, now, tx, is_settings); }
    let (post_urgent, cache) = (urgent_persist_ver(s), s.kernel.slots.untracked(&SIDE_PERSIST));
    cache.last_urgent.set(Some(post_urgent));
    let next_clean = (!changed && !cache.has_async_work(outcome_before))
        .then(|| imp::clean_tick_next_due(s, now, is_settings)).flatten()
        .map(|next_due_clock| CleanPersistTick { tracked_epoch: rune::tracked::current_mutation_epoch(), checkout_ver: s.checkout.version(), async_outcome_gen: outcome_before, next_due_clock, is_settings });
    cache.clean_tick.set(next_clean);
    changed
}

impl App {
    pub fn save_on_close(&mut self) {
        if self.window.is_settings() {
            <App as RestoreHost>::before_close(self);
            <App as RestoreHost>::after_close(self);
            <App as RestoreHost>::storage_flush(self, FlushReason::Close, false);
            return;
        }
        self.flush_launch_saved();
        imp::save_on_close(self);
    }
    pub fn save_on_quit(&mut self) {
        if self.window.is_settings() { <App as RestoreHost>::after_quit(self); return; }
        self.flush_launch_saved();
        imp::save_on_quit(self);
    }
    pub(crate) fn arm_composer_draft_persist(&mut self, tx: &mut Tx) {
        if !crate::attended() || Tracked::untracked(&self.window).is_settings() || !matches!(*Tracked::untracked(&self.source), crate::Source::Live { .. }) { return; }
        let now = tx.clock();
        let flush = {
            let (v, r, srv) = (urgent_persist_ver(self), self.kernel.slots.untracked(&RESTORE), self.checkout.active_untracked());
            persist::arm_draft_persist(r, (v.composer, v.attach, v.quote, v.add_menu), (v.parked_drafts, v.tabs, v.route, v.checkout), srv, now, tx)
        };
        imp::arm_undo_settle(self, now, tx);
        if flush { let _paused = rune::tracked::Paused::new(); persist::flush_pending_active_draft(self); }
    }
    pub(crate) fn poll_places(&mut self, now: f64, tx: &mut Tx) -> bool { imp::poll_places(self, now, tx) }
    pub(crate) fn poll_preview(&mut self, now: bool) { imp::poll_preview(self, now); }
    pub(crate) fn poll_undo(&mut self, now: f64, tx: &mut Tx) { imp::poll_undo(self, now, tx); }
}

#[cfg(not(all(target_arch = "wasm32", rune_wasm_split)))]
mod eager {
    use opencode_feature_restore::{persist, preview, undo};
    use opencode_kernel::KernelBuilder;
    use rune::{Tracked, Tx};
    use super::RESTORE;
    use crate::App;
    #[inline] pub(super) fn register(_builder: &mut KernelBuilder<App>) {}
    #[inline] pub(super) fn note_flushed(_s: &App, _force: bool) {}
    #[inline] pub(super) fn note_unhydrated() {}
    #[inline] pub(super) fn clean_tick_next_due(s: &App, now: f64, is_settings: bool) -> Option<f64> { persist::clean_tick_next_due(s, now, is_settings) }
    #[inline] pub(super) fn save_on_close(s: &mut App) { opencode_feature_restore::save_on_close(s); }
    #[inline] pub(super) fn save_on_quit(s: &mut App) { opencode_feature_restore::save_on_quit(s); }
    #[inline] pub(super) fn arm_undo_settle(s: &mut App, now: f64, tx: &mut Tx) {
        let (r, win, srv) = (s.kernel.slots.untracked(&RESTORE), &Tracked::untracked(&s.window).id, s.checkout.active_untracked());
        undo::arm_undo_settle(r, win, srv, Tracked::untracked(&s.composer), Tracked::version(&s.composer), now, tx);
    }
    #[inline] pub(super) fn poll_places(s: &mut App, now: f64, tx: &mut Tx) -> bool { opencode_feature_restore::poll_places(s, now, tx) }
    #[inline] pub(super) fn poll_preview(s: &mut App, now: bool) { preview::poll_preview_side(s, now); }
    #[inline] pub(super) fn poll_undo(s: &mut App, now: f64, tx: &mut Tx) { undo::poll_undo(s, now, tx); }
    #[inline] pub(super) fn poll_persist_tick_side(s: &mut App, now: f64, tx: &mut Tx, is_settings: bool) -> bool { persist::poll_persist_tick_side(s, now, tx, is_settings) }
}

#[cfg(all(target_arch = "wasm32", rune_wasm_split))]
mod lazy {
    use std::cell::{Cell, RefCell};
    use std::collections::VecDeque;
    use std::hash::{DefaultHasher, Hash, Hasher};
    use std::sync::{Arc, Mutex, atomic::{AtomicBool, AtomicU64, Ordering}};
    use opencode_feature_restore::{RestoreHost, RestoreVersions, host, persist, places};
    use opencode_kernel::{KernelBuilder, Slot};
    use opencode_kit::{model::{CompactionStatus, Message, Part, ToolStatus}, servers::ServerKey};
    use opencode_storage::{FlushReason, Lookup};
    use rune::{Tracked, Tx, WakeKey, Waker, split::{SplitSlot, slot}, tracked::Paused};
    use super::{InPersistTickGuard, RESTORE, SIDE_PERSIST};
    use crate::{App, Route, jobs::Apply, servers::runtime::same_peer_key, surfaces::split::{LoadPhase, slot_failed_stale, wake_app}};

    /// Even static `WakeKey` (`b"rstr_snp"`, LSB `0`, disjoint from `cold_pack` and restore keys).
    const RESTORE_SNAPSHOTS_WAKE_KEY: WakeKey = WakeKey::new(0x7273_7472_5f73_6e70);
    const MAX_PENDING_COPIES: usize = 64;
    const MAX_PENDING_DEPARTED: usize = 16;
    const MAX_RETRY_ATTEMPTS: u32 = 8;
    const RETRY_BASE_SECS: f64 = 5.0;
    const RETRY_MAX_SECS: f64 = 60.0;
    const PERSIST_SETTLE_SECS: f64 = 1.0;
    const PERSIST_MAX_WAIT_SECS: f64 = 2.0;
    const PERSIST_BUSY_DEFER_SECS: f64 = 0.032;
    const PERSIST_BUSY_MAX_WAIT_SECS: f64 = 5.0;

    /// Per-window split slot (`0` new `App` fields; allocated lazily on first snapshot demand).
    static RESTORE_SNAPSHOTS_SPLIT: Slot<RestoreSnapshotsSplit> = Slot::new_untracked_mut();
    struct EmptyUndoKey { window: String, key: String, tabs_ver: u64, checkout_ver: u64, parked_ver: u64 }
    #[derive(Clone, Copy)]
    struct PlacesGate { last_ver: (u64, u64, u64, u64, bool), init_places: u64, init_expanded: u64, last_expanded: u64 }
    #[derive(Clone, Copy)]
    struct UnloadedPersist { flushed: Option<RestoreVersions>, seen: Option<RestoreVersions>, dirty_since: Option<f64>, due: Option<f64>, saw_unhydrated: bool, seen_hydrated: bool, side_deferred: bool }
    const EMPTY_PERSIST: UnloadedPersist = UnloadedPersist { flushed: None, seen: None, dirty_since: None, due: None, saw_unhydrated: false, seen_hydrated: false, side_deferred: false };

    thread_local! {
        static HOST_WAKE: RefCell<Option<Waker>> = const { RefCell::new(None) };
        static LAST_EMPTY_UNDO: RefCell<Option<EmptyUndoKey>> = const { RefCell::new(None) };
        static PLACES_GATE: Cell<Option<PlacesGate>> = const { Cell::new(None) };
        static UNLOADED_PERSIST: Cell<UnloadedPersist> = const { Cell::new(EMPTY_PERSIST) };
    }

    /// `Copy` vtable of plain function pointers returned across `#[rune::split("restore_snapshots")]`.
    #[derive(Clone, Copy)]
    struct RestoreSnapshotsModule {
        ask_copy: fn(&mut App, &ServerKey, &str), save_departed: fn(&mut App, &ServerKey, &str),
        clean_tick_next_due: fn(&App, f64, bool) -> Option<f64>, poll_persist_tick_side: fn(&mut App, f64, &mut Tx, bool) -> bool,
        poll_preview_side: fn(&mut App, bool), poll_places: fn(&mut App, f64, &mut Tx) -> bool,
        poll_undo: fn(&mut App, f64, &mut Tx), arm_undo_settle: fn(&mut App, f64, &mut Tx),
        save_on_close: fn(&mut App), save_on_quit: fn(&mut App),
        stash_background_boot_previews: fn(&mut App), clear_boot_preview: fn(&mut App, &ServerKey, &str),
        hydrate_boot_preview: fn(&mut App, &str) -> bool, trim_restore: fn(&mut App, bool, Option<&dyn Fn(&ServerKey) -> bool>),
    }

    mod loader {
        use std::{collections::VecDeque, sync::Arc};
        use opencode_feature_restore::{RestoreHost, copies, persist, preview, undo};
        use opencode_kit::{model::Message, servers::ServerKey};
        use rune::{Tracked, Tx};
        use super::super::RESTORE;
        use super::{RestoreSnapshotsModule, has_settled_preview};
        use crate::{App, servers::runtime::{same_peer_key, with_server_no_snap}};

        fn arm_undo_impl(s: &mut App, now: f64, tx: &mut Tx) {
            let (r, win, srv) = (s.kernel.slots.untracked(&RESTORE), &Tracked::untracked(&s.window).id, s.checkout.active_untracked());
            undo::arm_undo_settle(r, win, srv, Tracked::untracked(&s.composer), Tracked::version(&s.composer), now, tx);
        }
        fn trim_impl(s: &mut App, force: bool, can_drop: Option<&dyn Fn(&ServerKey) -> bool>) { opencode_feature_restore::trim_restore(s, force, can_drop); }
        fn save_departed_on_active(s: &mut App, server: &ServerKey, id: &str) {
            if !same_peer_key(server, s.checkout.active_untracked()) { return; }
            let (copy_bytes, preview_bytes, updated) = {
                let Some(t) = Tracked::untracked(&s.transcripts).get(id) else { return };
                if !has_settled_preview(s, id, &t.messages, false) { return; }
                let copy = (!t.has_cold() || t.messages.len() >= 200).then(|| copies::encode(&t.messages));
                let turn = Tracked::untracked(&s.timeline_fx.ends).place(id)
                    .and_then(|(row, _)| session_view::timeline::row_message(s, t, &row))
                    .map(|at| t.messages[..=at.min(t.messages.len() - 1)].iter().rposition(|m| matches!(m, Message::User { .. })).unwrap_or(0));
                (copy, preview::encode(&t.messages, turn), s.session(id).map_or(0, |info| info.updated))
            };
            let norm = <App as RestoreHost>::normalize_peer_key(s, server);
            let (srv, sid) = (norm.as_str().to_owned(), id.to_owned());
            if !preview_bytes.is_empty() && Tracked::untracked(&s.tabs).iter().any(|tab| !tab.is_draft() && tab.id == id && same_peer_key(&tab.server, server)) {
                crate::storage::set_preview(&srv, &sid, Some((updated, Arc::from(preview_bytes))));
            }
            let Some(bytes) = copy_bytes else { return };
            let data: Arc<[u8]> = bytes.into();
            crate::storage::with_storage(move |st| {
                st.caches().put(&format!("rune.copy\n{srv}\n{sid}"), i64::from(opencode_kit::model::preview::VERSION), data);
                let store = st.clone();
                st.state().load(&["rune.copies"], Some(Box::new(move || {
                    let mut index: VecDeque<(String, String)> = store.state().json("rune.copies", "index").unwrap_or_default();
                    if index.front().is_some_and(|(s0, i0)| *s0 == srv && *i0 == sid) && index.len() <= 8 && !index.iter().skip(1).any(|(s0, i0)| *s0 == srv && *i0 == sid) { return; }
                    index.retain(|(s0, i0)| !(*s0 == srv && *i0 == sid));
                    index.push_front((srv, sid));
                    let evicted = index.split_off(index.len().min(8));
                    store.state().set_json("rune.copies", "index", &index);
                    for (s0, i0) in evicted { store.caches().discard(&format!("rune.copy\n{s0}\n{i0}")); }
                })));
            });
        }
        fn save_departed_impl(s: &mut App, server: &ServerKey, id: &str) {
            if same_peer_key(server, s.checkout.active_untracked()) { save_departed_on_active(s, server, id); }
            else { let _ran = with_server_no_snap(s, server, |app| save_departed_on_active(app, server, id)); }
        }
        fn build_module() -> RestoreSnapshotsModule {
            RestoreSnapshotsModule {
                ask_copy: |s, srv, id| copies::ask_copy(s, srv, id), save_departed: save_departed_impl,
                clean_tick_next_due: |s, now, is_settings| persist::clean_tick_next_due(s, now, is_settings),
                poll_persist_tick_side: |s, now, tx, is_settings| persist::poll_persist_tick_side(s, now, tx, is_settings),
                poll_preview_side: |s, now| preview::poll_preview_side(s, now), poll_places: |s, now, tx| opencode_feature_restore::poll_places(s, now, tx),
                poll_undo: |s, now, tx| undo::poll_undo(s, now, tx), arm_undo_settle: arm_undo_impl,
                save_on_close: |s| opencode_feature_restore::save_on_close(s), save_on_quit: |s| opencode_feature_restore::save_on_quit(s),
                stash_background_boot_previews: |s| opencode_feature_restore::stash_background_boot_previews(s),
                clear_boot_preview: |s, srv, id| preview::clear_boot_preview(s, srv, id),
                hydrate_boot_preview: |s, id| preview::hydrate_boot_preview(s, id), trim_restore: trim_impl,
            }
        }
        #[rune::split("restore_snapshots")]
        pub(super) async fn load() -> RestoreSnapshotsModule { build_module() }
    }

    #[derive(Default)]
    struct PendingWork { copies: VecDeque<(ServerKey, String)>, departed: VecDeque<(ServerKey, String)>, persist: bool, preview_now: bool, undo: bool, places: bool, stash_boot: bool, trim: Option<bool> }
    impl PendingWork {
        fn has_any(&self) -> bool { !self.copies.is_empty() || !self.departed.is_empty() || self.persist || self.preview_now || self.undo || self.places || self.stash_boot || self.trim.is_some() }
    }
    struct RestoreSnapshotsSplit { slot: SplitSlot<RestoreSnapshotsModule>, phase: LoadPhase, schedule_poll: Option<Waker>, wake_gate: Arc<WakeGate>, stale_waker_set: bool, retry_after: Option<f64>, retry_attempt: u32, pending: PendingWork }
    impl Default for RestoreSnapshotsSplit {
        fn default() -> Self {
            Self { slot: slot(loader::load).with_wake_key(RESTORE_SNAPSHOTS_WAKE_KEY), phase: LoadPhase::Idle, schedule_poll: None, wake_gate: Arc::default(), stale_waker_set: false, retry_after: None, retry_attempt: 0, pending: PendingWork::default() }
        }
    }
    #[derive(Clone, Copy)] enum Outcome { Pending, Failed, Ready { became_ready: bool } }
    type PollStep = (Outcome, Option<RestoreSnapshotsModule>, PendingWork);
    enum SnapshotDemand { None, Copy(ServerKey, String), Preview(ServerKey, String) }

    #[derive(Default)]
    struct WakeGate { next_gen: AtomicU64, armed_gen: AtomicU64, bits: AtomicU64, failed: AtomicBool }
    impl WakeGate {
        fn arm(&self, bits: u64, now_past_due: bool) -> Option<u64> {
            let same = self.bits.load(Ordering::Acquire) == bits;
            if same && (self.armed_gen.load(Ordering::Acquire) != 0 || (self.failed.load(Ordering::Acquire) && !now_past_due)) { return None; }
            let mut id = self.next_gen.fetch_add(1, Ordering::Relaxed).wrapping_add(1);
            if id == 0 { id = self.next_gen.fetch_add(1, Ordering::Relaxed).wrapping_add(1); }
            self.bits.store(bits, Ordering::Release);
            self.failed.store(false, Ordering::Release);
            self.armed_gen.store(id, Ordering::Release);
            Some(id)
        }
        fn mark_failed(&self, id: u64) { if self.take_fired(id) { self.failed.store(true, Ordering::Release); } }
        fn disarm(&self) { self.armed_gen.store(0, Ordering::Release); self.failed.store(false, Ordering::Release); }
        fn take_fired(&self, id: u64) -> bool { self.armed_gen.compare_exchange(id, 0, Ordering::AcqRel, Ordering::Acquire).is_ok() }
    }

    fn is_due(due: Option<f64>, now: f64) -> bool { due.is_none_or(|d| !d.is_finite() || (now.is_finite() && now >= d)) }
    #[inline] fn slot_ref(s: &App) -> Option<&RestoreSnapshotsSplit> { s.kernel.slots.try_untracked(&RESTORE_SNAPSHOTS_SPLIT) }
    #[inline] fn slot_init(s: &mut App) -> &mut RestoreSnapshotsSplit { s.kernel.slots.get_or_default_mut_untracked(&RESTORE_SNAPSHOTS_SPLIT) }
    #[inline] fn ready_module(s: &App) -> Option<RestoreSnapshotsModule> { let st = slot_ref(s)?; (st.phase == LoadPhase::Initialized).then(|| st.slot.value().copied()).flatten() }
    #[inline] fn is_slot_stale(st: &RestoreSnapshotsSplit) -> bool { matches!(st.phase, LoadPhase::Failed { stale: true }) || slot_failed_stale(&st.slot) == Some(true) }
    #[inline] fn is_actively_loading(st: &RestoreSnapshotsSplit) -> bool { st.slot.is_loading() && !st.slot.is_waiting_retry() }
    #[inline] fn can_start_slot(st: &RestoreSnapshotsSplit, failed_stale: Option<bool>) -> bool { !st.slot.is_loading() && !st.slot.is_waiting_retry() && (st.slot.is_idle() || failed_stale == Some(false)) }
    #[inline] fn retry_due(st: &RestoreSnapshotsSplit, now: f64) -> bool { matches!(st.phase, LoadPhase::Failed { stale: false }) && st.pending.has_any() && st.retry_after.is_some_and(|d| d.is_finite() && now.is_finite() && now >= d) }
    fn next_wake(st: &RestoreSnapshotsSplit) -> Option<f64> {
        if is_actively_loading(st) || (st.phase.is_requested() && st.slot.is_waiting_retry()) { return st.slot.next_wake_at(); }
        if matches!(st.phase, LoadPhase::Failed { stale: false }) && st.pending.has_any() { return st.retry_after; }
        None
    }

    fn build_poll_waker(s: &App, on_poll: fn(&mut App, &mut Tx) -> bool) -> Waker {
        let queued = Arc::new(AtomicBool::new(false));
        let deliver = { let _paused = Paused::new(); Mutex::new(s.deliverer()) };
        Arc::new(move || {
            if queued.swap(true, Ordering::AcqRel) { return; }
            let clear = Arc::clone(&queued);
            let job: Apply = Box::new(move |app: &mut App, tx: &mut Tx| { clear.store(false, Ordering::Release); let _polled = on_poll(app, tx); });
            match deliver.lock() { Ok(send) => send(job), Err(poisoned) => (poisoned.into_inner())(job) }
        })
    }

    fn arm_deadline(gate: &Arc<WakeGate>, schedule: &Waker, due: Option<f64>, now: f64) {
        let Some(due) = due.filter(|d| d.is_finite()) else { gate.disarm(); return; };
        if !now.is_finite() { return; }
        let Some(window) = web_sys::window() else { return };
        let Some(id) = gate.arm(due.to_bits(), now >= due) else { return };
        let (gate_clone, schedule) = (Arc::clone(gate), Arc::clone(schedule));
        let delay_ms = ((due - now).max(0.0) * 1000.0).ceil().clamp(1.0, 300_000.0);
        let mut scheduled = false;
        let promise = js_sys::Promise::new(&mut |resolve, _| {
            if let Ok(val) = js_sys::Reflect::get(&window, &wasm_bindgen::JsValue::from_str("setTimeout"))
                && let Ok(func) = wasm_bindgen::JsCast::dyn_into::<js_sys::Function>(val)
                && func.call2(&window, &resolve, &wasm_bindgen::JsValue::from_f64(delay_ms)).is_ok()
            { scheduled = true; return; }
            let _resolved = resolve.call0(&wasm_bindgen::JsValue::UNDEFINED);
        });
        if !scheduled { gate.mark_failed(id); return; }
        wasm_bindgen_futures::spawn_local(async move {
            let _waited = wasm_bindgen_futures::JsFuture::from(promise).await;
            if gate_clone.take_fired(id) { schedule(); }
        });
    }

    fn sync_wake(s: &App, tx: &mut Tx, due: Option<f64>, now: f64) {
        let valid = due.filter(|d| d.is_finite());
        if let Some(st) = slot_ref(s) {
            match st.schedule_poll.as_ref() { Some(schedule) => arm_deadline(&st.wake_gate, schedule, valid, now), None => st.wake_gate.disarm() }
        }
        if let Some(d) = valid { tx.wake_at_key(RESTORE_SNAPSHOTS_WAKE_KEY, d); }
        else { tx.cancel_wake(RESTORE_SNAPSHOTS_WAKE_KEY); }
    }

    fn ensure_waker(s: &mut App) {
        let (needs_poll, needs_stale) = slot_ref(s).map_or((true, true), |st| (st.schedule_poll.is_none(), !st.stale_waker_set));
        if !needs_poll && !needs_stale { return; }
        let Some(window_waker) = Tracked::untracked(&s.waker).clone() else { return };
        if needs_stale { rune::split::set_stale_build_waker(window_waker); }
        let schedule = needs_poll.then(|| HOST_WAKE.with(|c| c.borrow().clone()).unwrap_or_else(|| {
            let created = build_poll_waker(s, poll_slot);
            HOST_WAKE.with(|c| *c.borrow_mut() = Some(Arc::clone(&created)));
            created
        }));
        let st = slot_init(s);
        if needs_stale { st.stale_waker_set = true; }
        if let Some(schedule) = schedule { st.schedule_poll = Some(Arc::clone(&schedule)); st.slot.set_waker(schedule); }
    }

    pub(super) fn register(builder: &mut KernelBuilder<App>) { builder.add_setup("restore_snapshots.waker", setup_waker); }
    pub(super) fn note_unhydrated() {
        let mut st = UNLOADED_PERSIST.get();
        (st.saw_unhydrated, st.seen_hydrated, st.flushed, st.seen, st.dirty_since, st.due) = (true, false, None, None, None, None);
        UNLOADED_PERSIST.set(st);
    }
    pub(super) fn note_flushed(s: &App, force: bool) {
        if ready_module(s).is_some() { return; }
        let mut st = UNLOADED_PERSIST.get();
        (st.flushed, st.seen, st.dirty_since, st.due) = (<App as RestoreHost>::restore_versions(s), None, None, None);
        st.seen_hydrated |= s.kernel.slots.untracked(&RESTORE).hydrated();
        st.side_deferred = !force && <App as RestoreHost>::side_resizing(s);
        UNLOADED_PERSIST.set(st);
    }

    fn setup_waker(s: &mut App, waker: Waker) {
        if ready_module(s).is_some() { return; }
        rune::split::set_stale_build_waker(waker);
        let schedule = build_poll_waker(s, poll_slot);
        HOST_WAKE.with(|c| *c.borrow_mut() = Some(Arc::clone(&schedule)));
        let pending = s.kernel.slots.try_get_mut_untracked(&RESTORE_SNAPSHOTS_SPLIT).is_some_and(|st| {
            (st.stale_waker_set, st.schedule_poll) = (true, Some(Arc::clone(&schedule)));
            st.slot.set_waker(Arc::clone(&schedule));
            let failed_stale = slot_failed_stale(&st.slot);
            (st.phase.is_requested() && can_start_slot(st, failed_stale)) || is_actively_loading(st)
                || (st.phase.is_requested() && st.slot.is_waiting_retry()) || st.slot.value().is_some() || st.pending.has_any()
        });
        if pending { schedule(); }
    }

    fn settle_failure(st: &mut RestoreSnapshotsSplit, stale: bool, now: f64) -> PollStep {
        st.phase = LoadPhase::Failed { stale };
        st.wake_gate.disarm();
        if stale || st.retry_attempt >= MAX_RETRY_ATTEMPTS {
            st.pending = PendingWork::default();
            st.retry_after = (!stale && now.is_finite()).then(|| now + RETRY_MAX_SECS).filter(|d| d.is_finite());
            st.retry_attempt = 0;
        } else {
            let delay = (RETRY_BASE_SECS * f64::from(1u32 << st.retry_attempt.min(4))).min(RETRY_MAX_SECS);
            st.retry_after = (st.pending.has_any() && now.is_finite()).then(|| now + delay).filter(|d| d.is_finite());
            st.retry_attempt = st.retry_attempt.saturating_add(1);
        }
        (Outcome::Failed, None, PendingWork::default())
    }

    fn step_slot(s: &mut App, now: f64, tx: &mut Tx) -> PollStep {
        let st = slot_init(s);
        if is_slot_stale(st) { return settle_failure(st, true, now); }
        if retry_due(st, now) { st.retry_after = None; st.wake_gate.disarm(); st.phase = LoadPhase::Requested { retry: true }; }
        let failed_stale = slot_failed_stale(&st.slot);
        let drove = if let LoadPhase::Requested { retry } = st.phase && can_start_slot(st, failed_stale) {
            if st.slot.is_idle() {
                st.phase = LoadPhase::Requested { retry: false };
                st.slot.load(tx)
            } else if retry && failed_stale == Some(false) {
                st.phase = LoadPhase::Requested { retry: false };
                st.slot.retry(tx)
            } else { false }
        } else { false };
        let backoff_due = st.phase.is_requested() && st.slot.is_waiting_retry() && is_due(st.slot.next_wake_at(), now);
        if !drove && (is_actively_loading(st) || backoff_due || st.slot.value().is_some()) { let _polled = st.slot.poll(tx); }
        if let Some(module) = st.slot.value().copied() {
            let became_ready = st.phase != LoadPhase::Initialized;
            if became_ready { (st.phase, st.retry_after, st.retry_attempt) = (LoadPhase::Initialized, None, 0); st.wake_gate.disarm(); }
            return (Outcome::Ready { became_ready }, Some(module), std::mem::take(&mut st.pending));
        }
        if let Some(stale) = slot_failed_stale(&st.slot) { return settle_failure(st, stale, now); }
        (Outcome::Pending, None, PendingWork::default())
    }

    fn replay_pending(s: &mut App, module: RestoreSnapshotsModule, pending: PendingWork, tx: &mut Tx) -> bool {
        let mut changed = false;
        if pending.stash_boot { (module.stash_background_boot_previews)(s); }
        if s.persists() {
            let active = s.checkout.active_untracked().clone();
            for (server, id) in pending.copies {
                if same_peer_key(&server, &active) && !Tracked::untracked(&s.transcripts).contains_key(&id) { (module.ask_copy)(s, &server, &id); }
            }
            let now = tx.clock();
            if pending.persist {
                let is_settings = Tracked::untracked(&s.window).is_settings();
                let _guard = InPersistTickGuard::enter();
                changed |= (module.poll_persist_tick_side)(s, now, tx, is_settings);
            }
            if pending.preview_now { (module.poll_preview_side)(s, true); }
            let cur_route = match Tracked::untracked(&s.route) { Route::Session { server, id } => Some((server.clone(), id.clone())), _ => None };
            for (server, id) in pending.departed {
                if !cur_route.as_ref().is_some_and(|(cs, ci)| *ci == id && same_peer_key(cs, &server)) { (module.save_departed)(s, &server, &id); }
            }
            if pending.undo { (module.poll_undo)(s, now, tx); }
            if pending.places { changed |= (module.poll_places)(s, now, tx); }
        }
        if let Some(force) = pending.trim { (module.trim_restore)(s, force, None); }
        changed
    }

    fn poll_slot(s: &mut App, tx: &mut Tx) -> bool {
        if ready_module(s).is_some() { return false; }
        let now = tx.clock();
        let Some((needs_step, needs_waker)) = slot_ref(s).map(|st| {
            let failed_stale = slot_failed_stale(&st.slot);
            let recorded_stale = match st.phase { LoadPhase::Failed { stale } => Some(stale), _ => None };
            let backoff_due = st.phase.is_requested() && st.slot.is_waiting_retry() && is_due(st.slot.next_wake_at(), now);
            let step = (st.phase.is_requested() && can_start_slot(st, failed_stale)) || is_actively_loading(st)
                || backoff_due || retry_due(st, now) || (failed_stale.is_some() && failed_stale != recorded_stale) || st.slot.value().is_some();
            (step, st.schedule_poll.is_none())
        }) else { return false };
        if !needs_step { sync_wake(s, tx, slot_ref(s).and_then(next_wake), now); return false; }
        if needs_waker { ensure_waker(s); }
        let (outcome, module, pending) = step_slot(s, now, tx);
        match outcome {
            Outcome::Ready { became_ready } => {
                if became_ready {
                    sync_wake(s, tx, None, tx.clock());
                    HOST_WAKE.with(|c| *c.borrow_mut() = None);
                    LAST_EMPTY_UNDO.with(|c| *c.borrow_mut() = None);
                    PLACES_GATE.set(None);
                    UNLOADED_PERSIST.set(EMPTY_PERSIST);
                    if let Some(cache) = s.kernel.slots.try_untracked(&SIDE_PERSIST) { cache.clean_tick.set(None); }
                }
                let Some(module) = module else { return false };
                let changed = replay_pending(s, module, pending, tx);
                if changed { wake_app(s); }
                changed
            }
            Outcome::Failed | Outcome::Pending => { sync_wake(s, tx, slot_ref(s).and_then(next_wake), tx.clock()); false }
        }
    }

    fn request_load(s: &mut App, now: f64, tx: Option<&mut Tx>, update: impl FnOnce(&mut PendingWork)) -> bool {
        if slot_ref(s).is_some_and(|st| st.phase == LoadPhase::Initialized || is_slot_stale(st)) { return false; }
        ensure_waker(s);
        let st = slot_init(s);
        update(&mut st.pending);
        let in_backoff = matches!(st.phase, LoadPhase::Failed { stale: false }) && now.is_finite() && st.retry_after.is_some_and(|d| now < d);
        if in_backoff {
            let due = st.pending.has_any().then_some(st.retry_after).flatten();
            match tx {
                Some(tx) => sync_wake(s, tx, due, now),
                None => { if let Some(schedule) = st.schedule_poll.as_ref() { arm_deadline(&st.wake_gate, schedule, due, now); } }
            }
            return false;
        }
        if matches!(st.phase, LoadPhase::Failed { stale: false }) {
            st.retry_after = None;
            st.wake_gate.disarm();
            st.phase = LoadPhase::Requested { retry: true };
        } else if st.phase == LoadPhase::Idle {
            st.phase = LoadPhase::Requested { retry: false };
        }
        match tx {
            Some(tx) => poll_slot(s, tx),
            None => {
                let should_wake = st.slot.is_idle() || st.slot.value().is_some() || st.slot.is_failed()
                    || (st.slot.is_waiting_retry() && is_due(st.slot.next_wake_at(), now));
                if should_wake && let Some(schedule) = st.schedule_poll.clone().or_else(|| HOST_WAKE.with(|c| c.borrow().clone())) { schedule(); }
                false
            }
        }
    }

    fn enqueue_session(queue: &mut VecDeque<(ServerKey, String)>, cap: usize, server: ServerKey, id: String) {
        if queue.iter().any(|(srv, cid)| *cid == id && same_peer_key(srv, &server)) { return; }
        if queue.len() >= cap { let _evicted = queue.pop_front(); }
        queue.push_back((server, id));
    }

    fn next_unloaded_persist(mut st: UnloadedPersist, s: &App, now: f64, busy: bool, resizing: bool) -> UnloadedPersist {
        let r = s.kernel.slots.untracked(&RESTORE);
        if !r.hydrated() { return UnloadedPersist { saw_unhydrated: true, ..EMPTY_PERSIST }; }
        let Some(cur) = <App as RestoreHost>::restore_versions(s) else { st.flushed = None; return st; };
        let clear = |flushed, side_deferred| UnloadedPersist { flushed, seen: None, dirty_since: None, due: None, saw_unhydrated: st.saw_unhydrated, seen_hydrated: true, side_deferred };
        if !st.seen_hydrated {
            if st.saw_unhydrated || !now.is_finite() { return clear(Some(cur), resizing); }
            return UnloadedPersist { seen: Some(cur), dirty_since: Some(now), due: Some(now + PERSIST_SETTLE_SECS), seen_hydrated: true, ..st };
        }
        if (st.side_deferred && !resizing) || !now.is_finite() { return clear(Some(cur), false); }
        let (draft_p, route_p) = (r.has_pending_draft_debounce(), r.has_pending_route_draft_debounce());
        let mask = |p: RestoreVersions| RestoreVersions { composer: p.composer, attach: p.attach, quote: p.quote, add_menu: p.add_menu, ..cur };
        if let Some(prev) = st.flushed && !draft_p && !route_p && mask(prev) == prev { return clear(Some(cur), st.side_deferred); }
        let effective = match st.flushed { Some(prev) if draft_p => mask(prev), _ => cur };
        if st.flushed == Some(effective) { return clear(st.flushed, st.side_deferred); }
        let first = st.dirty_since.map_or(now, |f| f.min(now));
        let next_due = if st.seen == Some(effective) && st.dirty_since.is_some_and(|f| now >= f) {
            st.due.unwrap_or(now + PERSIST_SETTLE_SECS)
        } else {
            (now + PERSIST_SETTLE_SECS).min(first + PERSIST_MAX_WAIT_SECS).max(st.due.unwrap_or(0.0))
        };
        if now + 1e-6 >= next_due && (!busy || now + 1e-6 >= first + PERSIST_BUSY_MAX_WAIT_SECS) {
            let defer_side = resizing && st.flushed.is_none_or(|p| p.side != effective.side || p.tabs != effective.tabs || p.route != effective.route);
            return clear(Some(cur), st.side_deferred || defer_side);
        }
        (st.seen, st.dirty_since) = (Some(effective), Some(first));
        st.due = Some(if now + 1e-6 >= next_due { (now + PERSIST_BUSY_DEFER_SECS).min(first + PERSIST_BUSY_MAX_WAIT_SECS) } else { next_due });
        st
    }

    pub(super) fn clean_tick_next_due(s: &App, now: f64, is_settings: bool) -> Option<f64> {
        if let Some(m) = ready_module(s) { return (m.clean_tick_next_due)(s, now, is_settings); }
        if !now.is_finite() { return None; }
        let r = s.kernel.slots.untracked(&RESTORE);
        if persist::has_pending_restore_blobs(r) || <App as persist::RestoreSideHost>::has_aborted_side_writes(s) { return None; }
        if is_settings { return Some(f64::INFINITY); }
        if !r.hydrated() || r.has_pending_draft_debounce() || r.has_pending_route_draft_debounce() { return None; }
        if slot_ref(s).is_some_and(|st| st.phase.is_requested()) { return None; }
        let st = UNLOADED_PERSIST.get();
        if st.side_deferred { return None; }
        if let Some(due) = st.due { return (due.is_finite() && now < due - 1e-5).then_some(due - 1e-5); }
        st.flushed.is_some().then_some(f64::INFINITY)
    }

    fn has_settled_preview(s: &App, id: &str, messages: &[Message], now: bool) -> bool {
        if messages.is_empty() || Tracked::untracked(&s.pages).gap(id) || Tracked::untracked(&s.launch).cold_transcripts.contains_key(id) { return false; }
        if now { return true; }
        if s.session_busy(id) { return false; }
        let busy = match messages.last() {
            Some(Message::Assistant(a)) => (a.completed.is_none() && !a.has_error()) || a.parts.iter().any(|p| matches!(p, Part::Tool(t) if matches!(t.status, ToolStatus::Pending | ToolStatus::Running))),
            Some(Message::Note { step, .. }) => step.completed.is_none() || step.parts.iter().any(|p| matches!(p, Part::Tool(t) if matches!(t.status, ToolStatus::Pending | ToolStatus::Running))),
            Some(Message::Compaction(c)) => c.status == CompactionStatus::Running,
            _ => false,
        };
        !busy
    }

    fn active_snapshot_demand(s: &App) -> SnapshotDemand {
        let Route::Session { server, id } = Tracked::untracked(&s.route) else { return SnapshotDemand::None };
        if !same_peer_key(server, s.checkout.active_untracked()) { return SnapshotDemand::None; }
        let Some(t) = Tracked::untracked(&s.transcripts).get(id) else { return SnapshotDemand::Copy(server.clone(), id.clone()); };
        if has_settled_preview(s, id, &t.messages, false) { return SnapshotDemand::Preview(server.clone(), id.clone()); }
        SnapshotDemand::None
    }

    fn needs_undo_load(s: &App) -> bool {
        if !s.persists() || !crate::storage::is_ready() { return false; }
        let (window_id, composer) = (&Tracked::untracked(&s.window).id, Tracked::untracked(&s.composer));
        if window_id.is_empty() || composer.is_secure() { return false; }
        let r = s.kernel.slots.untracked(&RESTORE);
        let Some(key) = r.shown.as_deref() else { return false };
        if composer.history_len() != (0, 0) { return true; }
        let (tabs_ver, checkout_ver, parked_ver) = (Tracked::version(&s.tabs), s.checkout.version(), r.parked_drafts_version());
        if LAST_EMPTY_UNDO.with(|c| c.borrow().as_ref().is_some_and(|p| p.window == *window_id && p.key == key && p.tabs_ver == tabs_ver && p.checkout_ver == checkout_ver && p.parked_ver == parked_ver)) { return false; }
        let doc = format!("{}:undo:{}", opencode_storage::window_namespace(window_id), opencode_feature_restore::draft_tab_key(s, key).encode());
        match crate::storage::doc(&doc) {
            Lookup::Ready(None) => { LAST_EMPTY_UNDO.with(|c| *c.borrow_mut() = Some(EmptyUndoKey { window: window_id.clone(), key: key.to_owned(), tabs_ver, checkout_ver, parked_ver })); false }
            Lookup::Ready(Some(_)) | Lookup::Pending => true,
        }
    }

    fn places_hash(s: &App) -> u64 {
        let tabs = Tracked::untracked(&s.tabs);
        let shown = match Tracked::untracked(&s.route) { Route::Session { id, .. } => Some(id.as_str()), _ => None };
        let mut list = Tracked::untracked(&s.timeline_fx.ends).places(tabs.iter().filter(|t| !t.is_draft()).map(|t| t.id.as_str()).chain(shown.filter(|id| !tabs.iter().any(|t| !t.is_draft() && t.id == *id))));
        if list.is_empty() { return 0; }
        list.sort_unstable_by(|a, b| a.session.cmp(&b.session));
        let mut h = DefaultHasher::new();
        list.len().hash(&mut h);
        for p in &list { (p.session.as_str(), p.row.as_str(), if p.at.is_finite() { p.at.round().clamp(-1.0e9, 1.0e9) as i64 } else { 0 }, p.far).hash(&mut h); }
        h.finish()
    }

    fn expanded_hash(s: &App) -> u64 {
        let mut list: Vec<(&str, bool)> = Tracked::untracked(&s.timeline_fx.expanded).touched().map(|(k, v)| (k.as_str(), v)).collect();
        if list.is_empty() { return 0; }
        list.sort_unstable();
        let mut h = DefaultHasher::new();
        list.hash(&mut h);
        h.finish()
    }

    fn poll_due_unloaded(s: &mut App, now: f64, tx: &mut Tx) -> bool {
        let due_id = match Tracked::untracked(&s.route) { Route::Session { id, .. } if Tracked::untracked(&s.timeline_fx.ends).due(id) => Some(id.clone()), _ => None };
        let Some(id) = due_id else { host::cancel_place_wait_wake(s, tx); return false; };
        if places::land_place(s, &id, tx) { host::cancel_place_wait_wake(s, tx); return true; }
        let Some(deadline) = <App as RestoreHost>::wait_place(s, &id, now) else { host::cancel_place_wait_wake(s, tx); return true; };
        let changed = <App as RestoreHost>::read_toward_place(s, &id, tx);
        let next = match (Tracked::untracked(&s.timeline_fx.ends).due(&id), changed) {
            (true, true) => <App as RestoreHost>::wait_place(s, &id, now),
            (true, false) => Some(deadline),
            (false, _) => None,
        };
        let Some(at) = next.filter(|&at| at.is_finite() && now.is_finite() && at > now) else { host::cancel_place_wait_wake(s, tx); return changed; };
        if let Some(slot) = <App as RestoreHost>::place_wait_wake(s) {
            if slot.get().is_some_and(|prev| prev.to_bits() == at.to_bits() && prev > now) { return changed; }
            slot.set(Some(at));
        }
        tx.wake_at_key(host::PLACE_WAIT_WAKE_KEY, at);
        changed
    }

    fn flush_persisted_unloaded(s: &mut App) {
        if !s.persists() { return; }
        <App as RestoreHost>::leave_queue_edits(s);
        let _shown = opencode_feature_restore::show_draft(s);
        let _hydrated = opencode_feature_restore::hydrate_restore(s);
        opencode_feature_restore::poll_restore_now(s);
        places::flush_places(s);
        <App as RestoreHost>::flush_persisted_terminals(s);
    }
    pub(super) fn save_on_close(s: &mut App) {
        if let Some(m) = ready_module(s) { (m.save_on_close)(s); return; }
        <App as RestoreHost>::before_close(s); <App as RestoreHost>::commit_pending_undos(s);
        flush_persisted_unloaded(s);
        <App as RestoreHost>::after_close(s); <App as RestoreHost>::storage_flush(s, FlushReason::Close, false);
    }
    pub(super) fn save_on_quit(s: &mut App) {
        if let Some(m) = ready_module(s) { (m.save_on_quit)(s); return; }
        <App as RestoreHost>::commit_pending_undos(s); flush_persisted_unloaded(s);
        <App as RestoreHost>::notify_quitting(s); <App as RestoreHost>::after_quit(s);
    }
    pub(super) fn arm_undo_settle(s: &mut App, now: f64, tx: &mut Tx) {
        if let Some(m) = ready_module(s) { (m.arm_undo_settle)(s, now, tx); return; }
        if needs_undo_load(s) { let _polled = request_load(s, now, None, |p| p.undo = true); }
    }
    pub(super) fn poll_undo(s: &mut App, now: f64, tx: &mut Tx) {
        if let Some(m) = ready_module(s) { (m.poll_undo)(s, now, tx); return; }
        if needs_undo_load(s) { let _polled = request_load(s, now, Some(tx), |p| p.undo = true); }
    }
    pub(super) fn poll_places(s: &mut App, now: f64, tx: &mut Tx) -> bool {
        if let Some(m) = ready_module(s) { return (m.poll_places)(s, now, tx); }
        let mut changed = poll_due_unloaded(s, now, tx);
        if !s.persists() || Tracked::untracked(&s.window).id.is_empty() { return changed; }
        let ends = Tracked::untracked(&s.timeline_fx.ends);
        let shown = match Tracked::untracked(&s.route) { Route::Session { id, .. } => Some(id.as_str()), _ => None };
        let ver = (Tracked::version(&s.route), Tracked::version(&s.tabs), Tracked::version(&s.timeline_fx.ends), Tracked::version(&s.timeline_fx.expanded), shown.is_some_and(|id| !ends.at_end(id)));
        match PLACES_GATE.get() {
            None => { let (p, e) = (places_hash(s), expanded_hash(s)); PLACES_GATE.set(Some(PlacesGate { last_ver: ver, init_places: p, init_expanded: e, last_expanded: e })); }
            Some(mut g) if ver != g.last_ver || ver.4 => {
                let check_places = ver.0 != g.last_ver.0 || ver.1 != g.last_ver.1 || ver.2 != g.last_ver.2 || ver.4;
                let cur_places = if check_places { places_hash(s) } else { g.init_places };
                let cur_expanded = if ver.3 != g.last_ver.3 { expanded_hash(s) } else { g.last_expanded };
                (g.last_ver, g.last_expanded) = (ver, cur_expanded);
                PLACES_GATE.set(Some(g));
                if cur_places != g.init_places || cur_expanded != g.init_expanded { changed |= request_load(s, now, Some(tx), |p| p.places = true); }
            }
            Some(_) => {}
        }
        changed
    }
    pub(super) fn poll_preview(s: &mut App, now: bool) {
        if let Some(m) = ready_module(s) { (m.poll_preview_side)(s, now); return; }
        if !s.persists() { return; }
        let Route::Session { server, id } = Tracked::untracked(&s.route) else { return };
        if !same_peer_key(server, s.checkout.active_untracked()) { return; }
        if Tracked::untracked(&s.transcripts).get(id).is_some_and(|t| has_settled_preview(s, id, &t.messages, now)) {
            let (srv, sid, clock) = (server.clone(), id.clone(), *s.clock);
            let _polled = request_load(s, clock, None, |p| { enqueue_session(&mut p.departed, MAX_PENDING_DEPARTED, srv, sid); p.persist = true; p.preview_now |= now; });
        }
    }
    pub(super) fn poll_persist_tick_side(s: &mut App, now: f64, tx: &mut Tx, is_settings: bool) -> bool {
        if let Some(m) = ready_module(s) { return (m.poll_persist_tick_side)(s, now, tx, is_settings); }
        if !is_settings {
            let (busy, resizing) = (<App as RestoreHost>::persist_frame_busy(s), <App as RestoreHost>::side_resizing(s));
            persist::poll_restore_debounced(s, now, tx);
            if let Some(cache) = s.kernel.slots.try_untracked(&SIDE_PERSIST) { cache.hot.stamp.set(None); cache.rest.stamp.set(None); }
            UNLOADED_PERSIST.set(next_unloaded_persist(UNLOADED_PERSIST.get(), s, now, busy, resizing));
        }
        if is_settings || !s.persists() { return false; }
        match active_snapshot_demand(s) {
            SnapshotDemand::None => false,
            SnapshotDemand::Copy(server, id) => request_load(s, now, Some(tx), |p| { enqueue_session(&mut p.copies, MAX_PENDING_COPIES, server, id); p.persist = true; }),
            SnapshotDemand::Preview(server, id) => request_load(s, now, Some(tx), |p| { enqueue_session(&mut p.departed, MAX_PENDING_DEPARTED, server, id); p.persist = true; }),
        }
    }
    /// Stashes raw boot-packet preview bytes for non-active open tabs (`0`-load when absent).
    pub fn stash_background_boot_previews(s: &mut App) {
        if let Some(m) = ready_module(s) { (m.stash_background_boot_previews)(s); return; }
        let waiting = <App as RestoreHost>::sidecar_launch_waiting(s);
        let has_any = Tracked::untracked(&s.tabs).iter().any(|t| !t.is_draft() && (waiting || !t.server.is_sidecar()) && crate::storage::boot_preview(t.server.as_str(), &t.id).is_some());
        if has_any { let clock = *s.clock; let _polled = request_load(s, clock, None, |p| p.stash_boot = true); }
    }
    /// Drops any unconsumed boot preview for `(server, id)` (`0`-load while unloaded).
    pub fn clear_boot_preview(s: &mut App, server: &ServerKey, id: &str) {
        if let Some(m) = ready_module(s) { (m.clear_boot_preview)(s, server, id); }
    }
    /// Decodes any stashed boot preview for `id` on the active server (`0`-load when absent).
    pub fn hydrate_boot_preview(s: &mut App, id: &str) -> bool {
        if let Some(m) = ready_module(s) { return (m.hydrate_boot_preview)(s, id); }
        if !Tracked::untracked(&s.transcripts).contains_key(id) && crate::storage::boot_preview(s.checkout.active_untracked().as_str(), id).is_some() {
            let clock = *s.clock;
            let _polled = request_load(s, clock, None, |_| {});
        }
        false
    }
    /// Trims deferred copies, stale boot previews, and inactive draft slack once work exists.
    pub fn trim_restore(s: &mut App, force_deferred: bool, can_drop_boot_preview: Option<&dyn Fn(&ServerKey) -> bool>) {
        if let Some(m) = ready_module(s) { (m.trim_restore)(s, force_deferred, can_drop_boot_preview); return; }
        let clock = *s.clock;
        let _polled = request_load(s, clock, None, |p| { p.trim = Some(p.trim.unwrap_or(false) || force_deferred); });
    }
}
