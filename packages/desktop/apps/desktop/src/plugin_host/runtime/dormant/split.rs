//! Lazy WebAssembly code-splitting boundary (`#[rune::split("dormant_engine")]`) for
//! `opencode-feature-plugin-dormancy` (`dormant::core` and `dormant_sweep`) and the cold desktop
//! host adapter methods in `super::adapter`.
//!
//! Compiled strictly under `all(target_arch = "wasm32", rune_wasm_split)`. Native desktop and
//! unsplit `-Dev` web builds bypass this module completely and invoke `dormant::core`,
//! `dormant_sweep`, and the full `PluginDormancyHost` adapter synchronously with zero overhead.
//!
//! Uses `0` `WakeKey`s and `0` new `App` fields: `DORMANT_ENGINE_SPLIT` allocates lazily on first
//! demand via `Slot::new_untracked_mut()`, schedules polls via `App::later` (with
//! `rune::tracked::Paused`) and `build_poll_waker` (`App::deliverer()`), and arms transient retry
//! deadlines with `WakeGate` / `arm_deadline`. Idle `poll`, `poll_active_sleep`, `sleep_unused`,
//! and clean `save` return without triggering a chunk fetch on Frame 0. Early lifecycle mutations
//! and matching server events buffer in separate bounded, sequence-ordered queues (so streaming
//! events cannot evict `doze` or `wake` entries) and replay in exact causal order once
//! `dormant_engine` initializes, then mark `poll_state` dirty and wake the app.

// `deny` instead of `forbid`: `#[rune::split]` expands `#[allow(unsafe_code)]` with
// `#[unsafe(link_section)]` / `extern "C"` under `all(target_arch = "wasm32", rune_wasm_split)`.
#![deny(unsafe_code)]

use std::cell::{Cell, RefCell};
use std::collections::{BTreeMap, VecDeque};
use std::rc::Rc;
use std::sync::Arc;
use std::time::Duration;

use opencode_feature_plugin_dormancy::dormant::host::{
    ActiveRoute, AppHalfFlags, BoolAction, ContribsTarget, DeferredPlugin, DormancyAction as A,
    HostClock, HostQuery as Q, HostText, HostU64, NextDefer, PairQuery, PluginDormancyHost,
    PluginSlot, QuiescentCleanKey, ReadMode, ReadSideEffect, ServerEvent, ServerSourceEntry,
    SettingsPage, TimerQuery, TimingQuery, TranscriptProbe, VmScan, WarmthRefs, ZeroVmStamp,
};
use opencode_kernel::Slot;
use opencode_plugin_runtime::contribs::Contribs;
use opencode_plugin_runtime::dormant::{Asleep, Record, Records, Wait, Why};
use opencode_plugin_runtime::machines::Life;
use rune::split::{SplitSlot, slot};
use rune::tracked::Paused;
use rune::{Tracked, Tx, Waker};
use serde_json::Value;

use super::super::poll_state::{self, DormantReadiness, DormantWake, PluginPollSlot};
use super::super::{app_half, boot, engine, event_wakes, first_screen, lifecycle, sources};
use super::adapter::{self, NEXT_DEFER, cell_tv, embeds_tv, plugin_life, plugins_ref, plugins_untracked, slot_tv};
use crate::App;
use crate::plugin_host::aux_windows::AUX_MANAGER;
use crate::plugin_host::{PluginHost, drop_arc_value_off_ui, services};
use crate::surfaces::split::{WakeGate, arm_deadline, build_poll_waker, slot_failed_stale, wake_app};

const MAX_PENDING_OPS: usize = 256;
const MAX_PENDING_EVENTS: usize = 256;

/// Per-window lazy split slot (`0` new `App` fields, `0` `WakeKey`s).
static DORMANT_ENGINE_SPLIT: Slot<DormantEngineSplit> = Slot::new_untracked_mut();

#[derive(Clone, Copy, Default, PartialEq, Eq)]
enum LoadState { #[default] Idle, Requested { retry: bool }, Loading, Failed { stale: bool }, Ready }

#[derive(Clone, Copy)]
enum StepOutcome { Pending(Option<f64>), Failed { stale: bool }, Ready(DormantEngineModule) }

enum PendingOp {
    NoteStarted(String),
    Doze { id: String, record: Box<Record>, background: bool },
    Forget(String),
    Wake { id: String, why: Why },
    WakeSignal(String),
    Kind { kind: String, fns: Vec<String>, wake: bool },
    WakeLaunchers,
    WakeForRoute(String),
    NearSession(String),
    WantPills,
    WakeSettings,
    LocaleChanged,
    SleepRecorded(String),
    SleepUnused,
    Save,
}

struct PendingQueue {
    next_seq: u64,
    ops: VecDeque<(u64, PendingOp)>,
    events: VecDeque<(u64, ServerEvent)>,
}

impl PendingQueue {
    fn is_empty(&self) -> bool { self.ops.is_empty() && self.events.is_empty() }
    fn has_doze(&self) -> bool { self.ops.iter().any(|(_, op)| matches!(op, PendingOp::Doze { .. })) }
    fn take_seq(&mut self) -> u64 { let s = self.next_seq; self.next_seq = s.wrapping_add(1); s }

    fn pending_doze(&self, id: &str) -> Option<(&Record, bool)> {
        self.ops.iter().rev().find_map(|(_, op)| match op {
            PendingOp::Doze { id: pid, record, background } if pid == id => Some((record.as_ref(), *background)),
            _ => None,
        })
    }

    fn has_doze_matching(&self, mut pred: impl FnMut(&Record) -> bool) -> bool {
        self.ops.iter().any(|(_, op)| matches!(op, PendingOp::Doze { record, .. } if pred(record)))
    }

    fn push(&mut self, op: PendingOp) {
        if self.ops.len() >= MAX_PENDING_OPS {
            match self.ops.iter().position(|(_, e)| !matches!(e, PendingOp::Doze { .. })) {
                Some(idx) => { let _evicted = self.ops.remove(idx); }
                None => { let _evicted = self.ops.pop_front(); }
            }
        }
        let seq = self.take_seq();
        self.ops.push_back((seq, op));
    }

    fn replace(&mut self, op: PendingOp, same: impl Fn(&PendingOp) -> bool) {
        self.ops.retain(|(_, existing)| !same(existing));
        self.push(op);
    }

    fn push_once_after_doze(&mut self, op: PendingOp, same: impl Fn(&PendingOp) -> bool) {
        for (_, existing) in self.ops.iter().rev() {
            if same(existing) { return; }
            if matches!(existing, PendingOp::Doze { .. }) { break; }
        }
        self.push(op);
    }

    fn push_if_not_tail(&mut self, op: PendingOp, same: impl Fn(&PendingOp) -> bool) {
        if !self.ops.back().is_some_and(|(_, existing)| same(existing)) { self.push(op); }
    }

    fn push_wake(&mut self, id: String, why: Why) {
        for (_, op) in self.ops.iter_mut().rev() {
            match op {
                PendingOp::Wake { id: pid, why: prev } if pid.as_str() == id => {
                    if why == Why::Use || *prev == Why::Idle { *prev = why; }
                    return;
                }
                PendingOp::Doze { id: pid, .. } | PendingOp::Forget(pid) if pid.as_str() == id => break,
                _ => {}
            }
        }
        self.push(PendingOp::Wake { id, why });
    }

    fn drop_for_plugin(&mut self, id: &str) -> bool {
        let before = self.ops.len();
        self.ops.retain(|(_, op)| !matches!(
            op,
            PendingOp::Doze { id: pid, .. } | PendingOp::Wake { id: pid, .. } | PendingOp::NoteStarted(pid)
                if pid == id
        ));
        self.ops.len() != before
    }

    fn push_event(&mut self, server_id: &str, ty: &str, data: &Arc<Value>) -> Option<Arc<Value>> {
        let evicted = if self.events.len() >= MAX_PENDING_EVENTS {
            self.events.pop_front().map(|(_, (_, _, old))| old)
        } else {
            None
        };
        let seq = self.take_seq();
        self.events.push_back((seq, (server_id.to_owned(), ty.to_owned(), Arc::clone(data))));
        evicted
    }
}

type ShownPanelTabsFn = for<'a, 'b> fn(&'a App, &'b str) -> Vec<(&'a str, &'a str)>;

/// `Copy` vtable of plain function pointers returned across `#[rune::split("dormant_engine")]`.
#[derive(Clone, Copy)]
struct DormantEngineModule {
    note_started: fn(&mut App, usize),
    save: fn(&mut App),
    doze: fn(&mut App, usize, Record, bool),
    close: fn(&PluginHost),
    for_each_app_half: fn(&mut dyn FnMut(&str, &Contribs)),
    wake: fn(&mut App, &str, Why) -> bool,
    forget: fn(&mut App, &str),
    wake_owners: fn(&mut App, &dyn Fn(&Contribs) -> bool) -> bool,
    wake_signal: fn(&mut App, &str) -> bool,
    wake_kind: fn(&mut App, &str, &[&str]) -> bool,
    want_kind: fn(&mut App, &str, &[&str]) -> bool,
    wake_launchers: fn(&mut App) -> bool,
    want: fn(&App, &str),
    want_now: fn(&App, &str),
    wake_for_route: fn(&mut App, &str),
    near_session: fn(&App, &str),
    want_pills: fn(&App) -> bool,
    buffer_event: fn(&App, &str, &str, &Arc<Value>),
    readiness: fn(&App, bool) -> DormantReadiness,
    sync_idle_wake: fn(&App, DormantReadiness, &mut Tx) -> Option<f64>,
    poll: fn(&mut App, &mut Tx) -> bool,
    locale_changed: fn(&mut App),
    poll_active_sleep: fn(&mut App, &Tx) -> bool,
    sleep_recorded: fn(&mut App, &str) -> bool,
    sleep_unused: fn(&mut App),
    wake_settings: fn(&mut App) -> bool,
    record_matches_active_settings_page: fn(&App, &str, &Record) -> bool,
    route_on_non_ready_server_cover: fn(&App, &str, Option<&Record>) -> bool,
    host_query_cold: fn(&App, Q<'_>) -> bool,
    host_text: fn(&App, HostText) -> Option<&str>,
    host_scalar_cold: fn(&App, HostU64<'_>) -> u64,
    host_timing: fn(&App, TimingQuery<'_>) -> Option<Duration>,
    host_plugin_record_hash: fn(&App, usize, ReadMode) -> Option<String>,
    host_server_sources_all: fn() -> Vec<ServerSourceEntry>,
    host_running_app_half_ids: fn() -> Vec<String>,
    host_bundled_app_half_ids: fn() -> Vec<Rc<str>>,
    host_app_half_entries: fn(&App, &str) -> Vec<AppHalfFlags>,
    host_evict_app_half_compiled: fn(&dyn Fn(&str) -> bool) -> usize,
    host_active_settings_page: fn(&App) -> Option<SettingsPage<'_>>,
    host_active_route_untracked: fn(&App) -> ActiveRoute<'_>,
    host_shown_panel_tabs: ShownPanelTabsFn,
    host_transcript_probe: fn(&App, &str) -> TranscriptProbe,
    host_build_started_record: fn(&App, usize) -> Option<(String, Record)>,
    host_install_dormant_contribs: fn(&App, usize, Contribs) -> String,
    host_filter_pending_events: fn(&App, VecDeque<ServerEvent>) -> Vec<ServerEvent>,
    host_note_event: fn(&App, ReadSideEffect),
    host_adopt_asked_later: fn(&mut App, Vec<(String, Wait)>, &mut Tx) -> bool,
    host_run: fn(&mut App, A<'_>),
    host_run_bool: fn(&mut App, BoolAction<'_>) -> bool,
}

mod loader {
    use std::rc::Rc;

    use opencode_feature_plugin_dormancy::dormant::core;
    use opencode_feature_plugin_dormancy::dormant::host::PluginDormancyHost;
    use opencode_feature_plugin_dormancy::dormant_sweep;
    use opencode_plugin_runtime::contribs::Contribs;
    use opencode_plugin_runtime::dormant::Wait;
    use opencode_plugin_runtime::sources::Tier;
    use rune::Tx;

    use super::super::super::{app_half, boot, first_screen};
    use super::super::adapter;
    use super::DormantEngineModule;
    use crate::App;

    fn for_each_app_half_impl(visit: &mut dyn FnMut(&str, &Contribs)) {
        let _empty = adapter::each_app_half(|id, c| { visit(id, c); None::<()> });
    }
    fn wake_owners_impl(app: &mut App, owns: &dyn Fn(&Contribs) -> bool) -> bool {
        core::wake_owners_with_id(app, &|_: &dyn PluginDormancyHost, _: &str, c: &Contribs| owns(c))
    }
    fn running_app_half_ids_impl() -> Vec<String> { app_half::each(|a| Some(a.half.id.to_string())) }
    fn bundled_app_half_ids_impl() -> Vec<Rc<str>> { app_half::each(|a| (a.half.tier == Tier::Bundled).then(|| a.half.id.clone())) }
    fn evict_app_half_compiled_impl(keep: &dyn Fn(&str) -> bool) -> usize { app_half::evict_compiled(keep) }
    fn shown_panel_tabs_impl<'a>(app: &'a App, session: &str) -> Vec<(&'a str, &'a str)> { first_screen::shown_panel_tabs(app, session) }
    fn adopt_asked_later_impl(app: &mut App, asked: Vec<(String, Wait)>, tx: &mut Tx) -> bool { boot::adopt_asked_later(app, asked, tx) }

    #[inline(never)]
    fn build_module() -> DormantEngineModule {
        DormantEngineModule {
            note_started: |app, i| core::note_started(app, i),
            save: |app| core::save(app),
            doze: |app, i, record, bg| core::doze(app, i, record, bg),
            close: adapter::close,
            for_each_app_half: for_each_app_half_impl,
            wake: |app, id, why| core::wake(app, id, why),
            forget: |app, id| core::forget(app, id),
            wake_owners: wake_owners_impl,
            wake_signal: |app, signal| core::wake_signal(app, signal),
            wake_kind: |app, kind, fns| core::wake_kind(app, kind, fns),
            want_kind: |app, kind, fns| core::want_kind(app, kind, fns),
            wake_launchers: |app| core::wake_launchers(app),
            want: |app, id| core::want(app, id),
            want_now: |app, id| core::want_now(app, id),
            wake_for_route: |app, session| core::wake_for_route(app, session),
            near_session: |app, session| core::near_session(app, session),
            want_pills: |app| core::want_pills(app),
            buffer_event: |app, srv, ty, data| core::buffer_event(app, srv, ty, data),
            readiness: |app, input_waiting| core::readiness(app, input_waiting),
            sync_idle_wake: |app, state, tx| core::sync_idle_wake(app, state, tx),
            poll: |app, tx| core::poll(app, tx),
            locale_changed: |app| core::locale_changed(app),
            poll_active_sleep: |app, tx| dormant_sweep::poll_active_sleep(app, tx),
            sleep_recorded: |app, id| dormant_sweep::sleep_recorded(app, id),
            sleep_unused: |app| dormant_sweep::sleep_unused(app),
            wake_settings: |app| dormant_sweep::wake_settings(app),
            record_matches_active_settings_page: |app, id, rec| dormant_sweep::record_matches_active_settings_page(app, id, rec),
            route_on_non_ready_server_cover: |app, id, rec| dormant_sweep::route_on_non_ready_server_cover(app, id, rec),
            host_query_cold: adapter::eval_query_cold,
            host_text: adapter::text,
            host_scalar_cold: adapter::eval_scalar_cold,
            host_timing: adapter::timing,
            host_plugin_record_hash: adapter::plugin_record_hash,
            host_server_sources_all: adapter::server_sources_all,
            host_running_app_half_ids: running_app_half_ids_impl,
            host_bundled_app_half_ids: bundled_app_half_ids_impl,
            host_app_half_entries: adapter::app_half_entries,
            host_evict_app_half_compiled: evict_app_half_compiled_impl,
            host_active_settings_page: adapter::active_settings_page,
            host_active_route_untracked: adapter::active_route_untracked,
            host_shown_panel_tabs: shown_panel_tabs_impl,
            host_transcript_probe: adapter::transcript_probe,
            host_build_started_record: adapter::build_started_record,
            host_install_dormant_contribs: adapter::install_dormant_contribs,
            host_filter_pending_events: adapter::filter_pending_events,
            host_note_event: adapter::note_event,
            host_adopt_asked_later: adopt_asked_later_impl,
            host_run: adapter::run,
            host_run_bool: adapter::run_bool,
        }
    }

    #[rune::split("dormant_engine")]
    pub(super) async fn load() -> DormantEngineModule { build_module() }
}

struct DormantEngineSplit { slot: SplitSlot<DormantEngineModule>, schedule_poll: Option<Waker>, wake_gate: Arc<WakeGate> }
impl Default for DormantEngineSplit {
    fn default() -> Self { Self { slot: slot(loader::load), schedule_poll: None, wake_gate: Arc::default() } }
}
impl Drop for DormantEngineSplit {
    fn drop(&mut self) { self.wake_gate.disarm(); self.slot.clear_waker(); }
}

thread_local! {
    static READY_MODULE: Cell<Option<DormantEngineModule>> = const { Cell::new(None) };
    static STATE: Cell<LoadState> = const { Cell::new(LoadState::Idle) };
    static LATER_QUEUED: Cell<bool> = const { Cell::new(false) };
    static HOST_WAKE: RefCell<Option<Waker>> = const { RefCell::new(None) };
    static PENDING: RefCell<PendingQueue> = const {
        RefCell::new(PendingQueue { next_seq: 0, ops: VecDeque::new(), events: VecDeque::new() })
    };
}

#[inline] fn ready() -> Option<DormantEngineModule> { READY_MODULE.get() }
#[inline] fn is_stale_failed() -> bool { STATE.get() == LoadState::Failed { stale: true } }

fn clear_pending(drop_doze: bool) {
    let events = PENDING.with_borrow_mut(|q| {
        if drop_doze { q.ops.clear(); } else { q.ops.retain(|(_, op)| matches!(op, PendingOp::Doze { .. })); }
        std::mem::take(&mut q.events)
    });
    for (_, (_, _, val)) in events { drop_arc_value_off_ui(val); }
}

fn release_driver(s: &mut App) {
    HOST_WAKE.with_borrow_mut(|cell| *cell = None);
    if let Some(st) = s.kernel.slots.try_get_mut_untracked(&DORMANT_ENGINE_SPLIT) {
        st.wake_gate.disarm();
        st.slot.clear_waker();
        st.schedule_poll = None;
    }
}

fn ensure_waker(s: &mut App) -> bool {
    if s.kernel.slots.try_untracked(&DORMANT_ENGINE_SPLIT).is_some_and(|st| st.schedule_poll.is_some()) { return true; }
    let Some(waker) = Tracked::untracked(&s.waker).clone() else { return false };
    rune::split::set_stale_build_waker(waker);
    let schedule = match HOST_WAKE.with_borrow(Clone::clone) {
        Some(w) => w,
        None => {
            let built = { let _paused = Paused::new(); build_poll_waker(s, drive_poll) };
            HOST_WAKE.with_borrow_mut(|cell| *cell = Some(Arc::clone(&built)));
            built
        }
    };
    let st = s.kernel.slots.get_or_default_mut_untracked(&DORMANT_ENGINE_SPLIT);
    st.schedule_poll = Some(Arc::clone(&schedule));
    st.slot.set_waker(schedule);
    true
}

fn drive_poll_job(s: &mut App, tx: &mut Tx) { LATER_QUEUED.set(false); let _polled = drive_poll(s, tx); }

fn request_load(app: &App, retry_on_transient: bool) {
    if ready().is_some() { return; }
    let schedule = match STATE.get() {
        LoadState::Idle => { STATE.set(LoadState::Requested { retry: false }); true }
        LoadState::Failed { stale: false } if retry_on_transient => { STATE.set(LoadState::Requested { retry: true }); true }
        LoadState::Failed { stale: true } => { clear_pending(true); false }
        LoadState::Requested { .. } | LoadState::Loading | LoadState::Failed { stale: false } | LoadState::Ready => false,
    };
    if schedule && !LATER_QUEUED.replace(true) { let _paused = Paused::new(); app.later(Box::new(drive_poll_job)); }
}

fn enqueue(app: &App, retry: bool, f: impl FnOnce(&mut PendingQueue)) {
    if is_stale_failed() { return; }
    PENDING.with_borrow_mut(f);
    request_load(app, retry);
}

fn apply_pending_op(s: &mut App, m: DormantEngineModule, op: PendingOp) {
    match op {
        PendingOp::NoteStarted(id) => if let Some(i) = plugins_untracked(s).find(&id) { (m.note_started)(s, i); },
        PendingOp::Doze { id, record, background } => {
            let idx = { let p = plugins_untracked(s); p.find(&id).filter(|&i| matches!(p.list[i].life, Life::Discovered | Life::Loading)) };
            if let Some(i) = idx { (m.doze)(s, i, *record, background); }
        }
        PendingOp::Forget(id) => (m.forget)(s, &id),
        PendingOp::Wake { id, why } => { let _woke = (m.wake)(s, &id, why); }
        PendingOp::WakeSignal(signal) => { let _woke = (m.wake_signal)(s, &signal); }
        PendingOp::Kind { kind, fns, wake } => {
            let refs: Vec<&str> = fns.iter().map(String::as_str).collect();
            let _changed = if wake { (m.wake_kind)(s, &kind, &refs) } else { (m.want_kind)(s, &kind, &refs) };
        }
        PendingOp::WakeLaunchers => { let _woke = (m.wake_launchers)(s); }
        PendingOp::WakeForRoute(session) => (m.wake_for_route)(s, &session),
        PendingOp::NearSession(session) => (m.near_session)(s, &session),
        PendingOp::WantPills => { let _queued = (m.want_pills)(s); }
        PendingOp::WakeSettings => { let _woke = (m.wake_settings)(s); }
        PendingOp::LocaleChanged => (m.locale_changed)(s),
        PendingOp::SleepRecorded(id) => { let _slept = (m.sleep_recorded)(s, &id); }
        PendingOp::SleepUnused => (m.sleep_unused)(s),
        PendingOp::Save => (m.save)(s),
    }
}

fn flush_pending(s: &mut App, tx: &mut Tx, m: DormantEngineModule) -> bool {
    let (mut ops, mut events) = PENDING.with_borrow_mut(|q| (std::mem::take(&mut q.ops), std::mem::take(&mut q.events)));
    let had_work = !ops.is_empty() || !events.is_empty();
    loop {
        let next_is_event = match (ops.front(), events.front()) {
            (Some((os, _)), Some((es, _))) => *es < *os,
            (None, Some(_)) => true,
            (Some(_), None) => false,
            (None, None) => break,
        };
        if next_is_event {
            if let Some((_, (srv, ty, data))) = events.pop_front() { (m.buffer_event)(s, &srv, &ty, &data); }
        } else if let Some((_, op)) = ops.pop_front() {
            apply_pending_op(s, m, op);
        }
    }
    let has_asked = !plugins_untracked(s).dormant.asked.borrow().is_empty();
    if had_work || has_asked { let _woke = (m.poll)(s, tx); }
    had_work || has_asked
}

fn drive_poll(s: &mut App, tx: &mut Tx) -> bool {
    if let Some(m) = ready() {
        STATE.set(LoadState::Ready);
        let flushed = flush_pending(s, tx, m);
        if flushed { poll_state::mark_dirty(s); wake_app(s); }
        return flushed;
    }
    let retry = match STATE.get() {
        LoadState::Idle | LoadState::Ready | LoadState::Failed { .. } => return false,
        LoadState::Requested { retry } => Some(retry),
        LoadState::Loading => None,
    };
    if !ensure_waker(s) { return false; }
    let outcome = {
        let st = s.kernel.slots.get_or_default_mut_untracked(&DORMANT_ENGINE_SPLIT);
        let mut drove = false;
        if let Some(allow_retry) = retry {
            STATE.set(LoadState::Loading);
            if st.slot.is_idle() { drove = st.slot.load(tx); }
            else if allow_retry && st.slot.is_failed() { drove = st.slot.retry(tx); }
        }
        if !drove && (st.slot.is_loading() || st.slot.is_waiting_retry() || st.slot.value().is_some()) {
            let _polled = st.slot.poll(tx);
        }
        match st.slot.value().copied() {
            Some(module) => StepOutcome::Ready(module),
            None => match slot_failed_stale(&st.slot) {
                Some(stale) => StepOutcome::Failed { stale },
                None => StepOutcome::Pending((st.slot.is_loading() || st.slot.is_waiting_retry()).then(|| st.slot.next_wake_at()).flatten()),
            },
        }
    };
    match outcome {
        StepOutcome::Ready(module) => {
            READY_MODULE.set(Some(module));
            STATE.set(LoadState::Ready);
            release_driver(s);
            let _flushed = flush_pending(s, tx, module);
            poll_state::mark_dirty(s);
            wake_app(s);
            true
        }
        StepOutcome::Failed { stale } => { STATE.set(LoadState::Failed { stale }); release_driver(s); clear_pending(stale); false }
        StepOutcome::Pending(due) => {
            if let Some(st) = s.kernel.slots.try_untracked(&DORMANT_ENGINE_SPLIT) && let Some(schedule) = st.schedule_poll.as_ref() {
                arm_deadline(&st.wake_gate, schedule, due, tx.clock());
            }
            false
        }
    }
}

fn record_has_fn(record: &Record, kind: &str, key: &str, name: &str) -> bool {
    record.window.get(kind).is_some_and(|es| es.iter().any(|e| e.key == key && e.fns.iter().any(|f| f == name)))
}
fn record_listens(record: &Record, ty: &str) -> bool { record.events.iter().any(|p| ty.starts_with(p.as_str())) }

fn want_at(app: &App, id: &str, to: Wait) {
    if let Some(m) = ready() { match to { Wait::Next => (m.want_now)(app, id), Wait::Idle | Wait::FirstUse => (m.want)(app, id) } return; }
    if is_stale_failed() || (id == "debug" && !first_screen::debug_bar_shown()) || engine::is_failed(app) { return; }
    let p = plugins_untracked(app);
    let wants = p.dormant.asleep.get(id).is_some_and(|a| a.wait < to)
        || PENDING.with_borrow(|q| q.pending_doze(id).is_some_and(|(_, bg)| (if bg { Wait::Idle } else { Wait::FirstUse }) < to))
        || (to >= Wait::Next && p.is_deferred(id));
    if !wants { return; }
    let first = {
        let mut w = app.plugins.dormant.asked.borrow_mut();
        let empty = w.is_empty();
        match w.iter_mut().find(|(x, _)| x == id) { Some((_, cur)) => *cur = (*cur).max(to), None => w.push((id.to_owned(), to)) }
        empty
    };
    request_load(app, to >= Wait::Next);
    if first { wake_app(app); }
}

pub(super) fn note_started(app: &mut App, i: usize) {
    if let Some(m) = ready() { (m.note_started)(app, i); return; }
    if let Some(id) = plugins_untracked(app).list.get(i).map(|p| p.manifest.id.clone()) { enqueue(app, false, |q| q.push(PendingOp::NoteStarted(id))); }
}
pub(super) fn save(app: &mut App) {
    if let Some(m) = ready() { (m.save)(app); return; }
    let pending_write = PENDING.with_borrow(|q| q.ops.iter().any(|(_, op)| matches!(op, PendingOp::NoteStarted(_))));
    if app.plugins.dormant.records.is_dirty() || pending_write {
        enqueue(app, false, |q| q.push_if_not_tail(PendingOp::Save, |op| matches!(op, PendingOp::Save)));
    }
}
pub(super) fn doze(app: &mut App, i: usize, record: Record, background: bool) {
    if let Some(m) = ready() { (m.doze)(app, i, record, background); return; }
    if let Some(id) = plugins_untracked(app).list.get(i).map(|p| p.manifest.id.clone()) {
        let key = id.clone();
        enqueue(app, true, |q| q.replace(PendingOp::Doze { id, record: Box::new(record), background }, |op| matches!(op, PendingOp::Doze { id: pid, .. } if pid.as_str() == key)));
    }
}
pub(super) fn close(host: &PluginHost) {
    host.dormant.precompile.clear_all();
    if let Some(m) = ready() { (m.close)(host); return; }
    clear_pending(true);
    HOST_WAKE.with_borrow_mut(|cell| *cell = None);
    LATER_QUEUED.set(false);
    if !matches!(STATE.get(), LoadState::Ready | LoadState::Failed { stale: true }) { STATE.set(LoadState::Idle); }
}
pub(super) fn each_app_half<R>(mut f: impl FnMut(&str, &Contribs) -> Option<R>) -> Vec<R> {
    let mut out = Vec::new();
    if let Some(m) = ready() { (m.for_each_app_half)(&mut |id, c| { if let Some(r) = f(id, c) { out.push(r); } }); }
    out
}
pub(super) fn wake(app: &mut App, id: &str, why: Why) -> bool {
    if let Some(m) = ready() { return (m.wake)(app, id, why); }
    if why != Why::Use && engine::is_failed(app) { return false; }
    let p = plugins_untracked(app);
    let is_dormant = p.dormant.asleep.contains_key(id)
        || p.find(id).is_some_and(|i| matches!(p.list[i].life, Life::Dormant))
        || PENDING.with_borrow(|q| q.pending_doze(id).is_some());
    if is_dormant { enqueue(app, why == Why::Use, |q| q.push_wake(id.to_owned(), why)); }
    false
}
pub(super) fn forget(app: &mut App, id: &str) {
    if let Some(m) = ready() { (m.forget)(app, id); return; }
    let removed = PENDING.with_borrow_mut(|q| q.drop_for_plugin(id));
    let had_state = { let p = plugins_untracked(app); p.dormant.asleep.contains_key(id) || p.dormant.catch_up.contains_key(id) || p.find(id).is_some() || engine::ready(app).is_some() };
    if removed || had_state { app.plugins.dormant.catch_up.remove(id); enqueue(app, false, |q| q.push(PendingOp::Forget(id.to_owned()))); }
}
pub(super) fn wake_owners(app: &mut App, owns: impl Fn(&Contribs) -> bool) -> bool {
    if let Some(m) = ready() { return (m.wake_owners)(app, &owns); }
    let matched: Vec<String> = app.plugins.dormant.asleep.keys().filter(|id| app.plugins.half(id).is_some_and(|h| owns(&h.contribs.borrow()))).cloned().collect();
    if !matched.is_empty() || PENDING.with_borrow(PendingQueue::has_doze) {
        enqueue(app, true, |q| { for id in matched { q.push_wake(id, Why::Use); } });
    }
    false
}
pub(super) fn wake_signal(app: &mut App, signal: &str) -> bool {
    if let Some(m) = ready() { return (m.wake_signal)(app, signal); }
    let hit = app.plugins.dormant.asleep.values().any(|a| a.record.signals.iter().any(|s| s == signal))
        || PENDING.with_borrow(|q| q.has_doze_matching(|r| r.signals.iter().any(|s| s == signal)));
    if hit { enqueue(app, true, |q| q.push(PendingOp::WakeSignal(signal.to_owned()))); }
    false
}
pub(super) fn wake_kind(app: &mut App, kind: &str, fns: &[&str]) -> bool {
    if let Some(m) = ready() { return (m.wake_kind)(app, kind, fns); }
    enqueue(app, true, |q| q.push(PendingOp::Kind { kind: kind.to_owned(), fns: fns.iter().map(|&s| s.to_owned()).collect(), wake: true }));
    false
}
pub(super) fn want_kind(app: &mut App, kind: &str, fns: &[&str]) -> bool {
    if let Some(m) = ready() { return (m.want_kind)(app, kind, fns); }
    enqueue(app, true, |q| q.push(PendingOp::Kind { kind: kind.to_owned(), fns: fns.iter().map(|&s| s.to_owned()).collect(), wake: false }));
    false
}
pub(super) fn recorded_fn(app: &App, id: &str, kind: &str, key: &str, name: &str) -> bool {
    if let Some(a) = plugins_untracked(app).dormant.asleep.get(id) { return record_has_fn(&a.record, kind, key, name); }
    ready().is_none() && PENDING.with_borrow(|q| q.pending_doze(id).is_some_and(|(r, _)| record_has_fn(r, kind, key, name)))
}
pub(super) fn wake_launchers(app: &mut App) -> bool {
    if let Some(m) = ready() { return (m.wake_launchers)(app); }
    enqueue(app, true, |q| q.push_once_after_doze(PendingOp::WakeLaunchers, |op| matches!(op, PendingOp::WakeLaunchers)));
    false
}
pub(super) fn want(app: &App, id: &str) { want_at(app, id, Wait::Idle); }
pub(super) fn want_now(app: &App, id: &str) { want_at(app, id, Wait::Next); }
pub(super) fn wake_for_route(app: &mut App, session: &str) {
    if let Some(m) = ready() { (m.wake_for_route)(app, session); return; }
    event_wakes::prune_mismatched_badges(app);
    let any = !app.plugins.dormant.asleep.is_empty() || !app.plugins.boot.later().is_empty() || PENDING.with_borrow(PendingQueue::has_doze);
    if any { enqueue(app, true, |q| q.replace(PendingOp::WakeForRoute(session.to_owned()), |op| matches!(op, PendingOp::WakeForRoute(_)))); }
}
pub(super) fn near_session(app: &App, session: &str) {
    if let Some(m) = ready() { (m.near_session)(app, session); return; }
    if engine::is_failed(app) { return; }
    if !plugins_untracked(app).dormant.asleep.is_empty() || PENDING.with_borrow(PendingQueue::has_doze) {
        enqueue(app, false, |q| q.replace(PendingOp::NearSession(session.to_owned()), |op| matches!(op, PendingOp::NearSession(_))));
    }
}
pub(super) fn want_pills(app: &App) -> bool {
    if let Some(m) = ready() { return (m.want_pills)(app); }
    if engine::is_failed(app) { return false; }
    let has_pill = |r: &Record| r.window.get("composer_pills").is_some_and(|es| !es.is_empty());
    let any = app.plugins.dormant.asleep.values().any(|a| has_pill(&a.record)) || PENDING.with_borrow(|q| q.has_doze_matching(has_pill));
    if any { enqueue(app, false, |q| q.push_once_after_doze(PendingOp::WantPills, |op| matches!(op, PendingOp::WantPills))); }
    false
}
pub(super) fn buffer_event(app: &App, server_id: &str, ty: &str, data: &Arc<Value>) {
    if let Some(m) = ready() { (m.buffer_event)(app, server_id, ty, data); return; }
    if matches!(STATE.get(), LoadState::Failed { .. }) || !listens(app, ty) { return; }
    if let Some(old) = PENDING.with_borrow_mut(|q| q.push_event(server_id, ty, data)) { drop_arc_value_off_ui(old); }
    request_load(app, false);
}
pub(super) fn listens(app: &App, ty: &str) -> bool {
    if plugins_untracked(app).dormant.asleep.values().any(|a| record_listens(&a.record, ty)) { return true; }
    ready().is_none() && PENDING.with_borrow(|q| q.has_doze_matching(|r| record_listens(r, ty)))
}
pub(super) fn readiness(app: &App, input_waiting: bool) -> DormantReadiness {
    if let Some(m) = ready() { return (m.readiness)(app, input_waiting); }
    if matches!(STATE.get(), LoadState::Requested { .. }) && !LATER_QUEUED.get() && Tracked::untracked(&app.waker).is_some() {
        DormantReadiness::ReadyNow
    } else {
        DormantReadiness::Idle
    }
}
pub(super) fn sync_idle_wake(app: &App, state: DormantReadiness, tx: &mut Tx) -> Option<f64> {
    match ready() { Some(m) => (m.sync_idle_wake)(app, state, tx), None => None }
}
pub(super) fn poll(app: &mut App, tx: &mut Tx) -> bool {
    if let Some(m) = ready() { return (m.poll)(app, tx); }
    match STATE.get() {
        LoadState::Ready | LoadState::Failed { .. } => false,
        LoadState::Requested { .. } | LoadState::Loading => drive_poll(app, tx),
        LoadState::Idle => {
            let needs_load = !PENDING.with_borrow(PendingQueue::is_empty)
                || !plugins_untracked(app).dormant.asked.borrow().is_empty()
                || boot::has_ready_asked(app)
                || event_wakes::has_shown_dormant_pane(app);
            if !needs_load { return false; }
            STATE.set(LoadState::Requested { retry: false });
            drive_poll(app, tx)
        }
    }
}
pub(super) fn locale_changed(app: &mut App) {
    if let Some(m) = ready() { (m.locale_changed)(app); return; }
    if !app.plugins.dormant.asleep.is_empty() || PENDING.with_borrow(PendingQueue::has_doze) {
        enqueue(app, false, |q| q.push_once_after_doze(PendingOp::LocaleChanged, |op| matches!(op, PendingOp::LocaleChanged)));
    }
}
pub(in super::super) fn note_in_use(app: &App, id: &str) { plugins_untracked(app).dormant.active.note_in_use(id, *app.clock); }
pub(in super::super) fn poll_active_sleep(app: &mut App, tx: &Tx) -> bool { match ready() { Some(m) => (m.poll_active_sleep)(app, tx), None => false } }
pub(in super::super) fn sleep_recorded(app: &mut App, id: &str) -> bool {
    if let Some(m) = ready() { return (m.sleep_recorded)(app, id); }
    enqueue(app, false, |q| q.push(PendingOp::SleepRecorded(id.to_owned())));
    false
}
pub(in super::super) fn sleep_unused(app: &mut App) {
    if let Some(m) = ready() { (m.sleep_unused)(app); return; }
    if lifecycle::running_vm_count(app) == 0 && !app_half::has_running() && PENDING.with_borrow(PendingQueue::is_empty) { return; }
    enqueue(app, false, |q| q.push_if_not_tail(PendingOp::SleepUnused, |op| matches!(op, PendingOp::SleepUnused)));
}
pub(in super::super) fn wake_settings(app: &mut App) -> bool {
    if let Some(m) = ready() { return (m.wake_settings)(app); }
    enqueue(app, true, |q| q.replace(PendingOp::WakeSettings, |op| matches!(op, PendingOp::WakeSettings)));
    false
}
pub(in super::super) fn record_matches_active_settings_page(app: &App, id: &str, record: &Record) -> bool {
    if let Some(m) = ready() { return (m.record_matches_active_settings_page)(app, id, record); }
    if App::settings_open(app) { request_load(app, false); }
    false
}
pub(in super::super) fn route_on_non_ready_server_cover(app: &App, id: &str, record: Option<&Record>) -> bool {
    if let Some(m) = ready() { return (m.route_on_non_ready_server_cover)(app, id, record); }
    if adapter::active_route_server_key(app).and_then(|k| k.split_once(':')).is_some_and(|(owner, _)| owner == id) { request_load(app, false); }
    false
}

impl PluginDormancyHost for App {
    fn asleep(&self, mode: ReadMode) -> &BTreeMap<String, Asleep> { &plugins_ref(self, mode).dormant.asleep }
    fn asleep_mut(&mut self) -> &mut BTreeMap<String, Asleep> { &mut self.plugins.dormant.asleep }
    fn asked(&self, mode: ReadMode) -> &RefCell<Vec<(String, Wait)>> { &plugins_ref(self, mode).dormant.asked }
    fn records(&self, mode: ReadMode) -> &Records { &plugins_ref(self, mode).dormant.records }
    fn records_mut(&mut self) -> &mut Records { &mut self.plugins.dormant.records }
    fn ensure_records_mut(&mut self) -> &mut Records { let d = &mut self.plugins.dormant; d.ensure_read(); &mut d.records }
    fn catch_up_mut(&mut self) -> &mut BTreeMap<String, Vec<ServerEvent>> { &mut self.plugins.dormant.catch_up }
    fn watchdog_retries_mut(&mut self) -> &mut BTreeMap<String, u8> { &mut self.plugins.dormant.watchdog_retries }
    fn idle_wake_untracked(&self) -> &DormantWake { &plugins_untracked(self).dormant.idle_wake }
    fn next_defer_cell(&self) -> Option<&Cell<NextDefer>> { self.kernel.slots.try_untracked(&NEXT_DEFER).map(|s| &s.0) }
    fn next_defer_cell_or_init(&mut self) -> &Cell<NextDefer> { &self.kernel.slots.get_or_default_untracked(&NEXT_DEFER).0 }
    fn poll_slot_untracked(&self) -> Option<&PluginPollSlot> { self.kernel.slots.try_untracked(&super::PLUGIN_POLL_STATE) }
    fn warmth_untracked(&self) -> WarmthRefs<'_> { let a = &plugins_untracked(self).dormant.active; WarmthRefs { sweep: &a.sweep, warmth: &a.warmth, code_block_cache: &a.code_block_cache } }
    fn query(&self, query: Q<'_>) -> bool { match adapter::eval_query_hot(self, query) { Some(v) => v, None => match ready() { Some(m) => (m.host_query_cold)(self, query), None => false } } }
    fn text(&self, query: HostText) -> Option<&str> { match ready() { Some(m) => (m.host_text)(self, query), None => None } }
    fn scalar(&self, query: HostU64<'_>) -> u64 { match adapter::eval_scalar_hot(self, query) { Some(v) => v, None => match ready() { Some(m) => (m.host_scalar_cold)(self, query), None => 0 } } }
    fn clock_secs(&self, query: HostClock) -> f64 { match query { HostClock::Window => *self.clock, HostClock::AppHalfNow(now) => app_half::clock_now(now) } }
    fn timing(&self, query: TimingQuery<'_>) -> Option<Duration> { match ready() { Some(m) => (m.host_timing)(self, query), None => None } }
    fn pair(&self, query: PairQuery) -> (u64, u64) { match query { PairQuery::TranscriptCellTv => cell_tv(&self.transcripts), PairQuery::SessionSignalVersion(id, ver) => self.transcript_edits.session_signal_version(id, ver) } }
    fn plugin_slot(&self, index: usize, mode: ReadMode) -> PluginSlot<'_> { let p = &plugins_ref(self, mode).list[index]; PluginSlot { id: p.manifest.id.as_str(), tier: p.tier, life: plugin_life(&p.life), has_app_half_manifest: p.manifest.app.is_some(), supports_dormancy: sources::supports_dormancy(p.tier) } }
    fn find_plugin(&self, id: &str, mode: ReadMode) -> Option<usize> { plugins_ref(self, mode).find(id) }
    fn plugin_record_hash(&self, index: usize, mode: ReadMode) -> Option<String> { match ready() { Some(m) => (m.host_plugin_record_hash)(self, index, mode), None => None } }
    fn any_deferred(&self, mode: ReadMode, pred: &mut dyn FnMut(DeferredPlugin<'_>) -> bool) -> bool { plugins_ref(self, mode).boot.later().iter().any(|f| pred(DeferredPlugin { id: f.manifest.id.as_str(), tier: f.tier })) }
    fn with_contribs(&self, target: ContribsTarget<'_>, mode: ReadMode, f: &mut dyn FnMut(&Contribs) -> bool) -> bool { let p = plugins_ref(self, mode); match target { ContribsTarget::ById(id) => p.half(id).is_some_and(|h| f(&h.contribs.borrow())), ContribsTarget::At(i) => f(&p.list[i].half.contribs.borrow()) } }
    fn source_contributions(&self, id: &str) -> &'static [&'static str] { sources::contributions(id) }
    fn server_sources_all(&self) -> Vec<ServerSourceEntry> { match ready() { Some(m) => (m.host_server_sources_all)(), None => Vec::new() } }
    fn running_app_half_ids(&self) -> Vec<String> { match ready() { Some(m) => (m.host_running_app_half_ids)(), None => Vec::new() } }
    fn bundled_app_half_ids(&self) -> Vec<Rc<str>> { match ready() { Some(m) => (m.host_bundled_app_half_ids)(), None => Vec::new() } }
    fn app_half_entries(&self, id: &str) -> Vec<AppHalfFlags> { match ready() { Some(m) => (m.host_app_half_entries)(self, id), None => Vec::new() } }
    fn evict_app_half_compiled(&self, keep: &dyn Fn(&str) -> bool) -> usize { match ready() { Some(m) => (m.host_evict_app_half_compiled)(keep), None => 0 } }
    fn active_settings_page(&self) -> Option<SettingsPage<'_>> { match ready() { Some(m) => (m.host_active_settings_page)(self), None => None } }
    fn active_route_untracked(&self) -> ActiveRoute<'_> { match ready() { Some(m) => (m.host_active_route_untracked)(self), None => ActiveRoute::Home } }
    fn shown_panel_tabs(&self, session: &str) -> Vec<(&str, &str)> { match ready() { Some(m) => (m.host_shown_panel_tabs)(self, session), None => Vec::new() } }
    fn transcript_probe(&self, session: &str) -> TranscriptProbe { match ready() { Some(m) => (m.host_transcript_probe)(self, session), None => TranscriptProbe::Missing } }
    fn capture_zero_vm_stamp(&self, tx: &Tx, has_dormant_due: bool) -> ZeroVmStamp { adapter::capture_zero_vm_stamp(self, tx, has_dormant_due) }
    fn capture_quiescent_clean_key(&self, tx: &Tx, has_dormant_due: bool) -> QuiescentCleanKey { adapter::capture_quiescent_clean_key(self, tx, has_dormant_due) }
    fn scan_running_vms(&self) -> VmScan { adapter::scan_running_vms(self) }
    fn render_anchor_state(&self) -> (u64, bool) { services::timeline::render_anchor_state(self) }
    fn capture_running_vm_cells(&self) -> [(u64, u64); 10] {
        [
            cell_tv(&self.plugins), cell_tv(&self.route), cell_tv(&self.tabs),
            crate::panels::structural_version(self), slot_tv(self, &crate::settings::SETTINGS_SCREEN),
            slot_tv(self, &crate::settings::SETTINGS_PAGES),
            (Tracked::id(self.checkout.tracked()), self.checkout.version()),
            slot_tv(self, &AUX_MANAGER), embeds_tv(self), slot_tv(self, &services::timeline::TIMELINE_NAV),
        ]
    }
    fn timer_deadline(&self, query: TimerQuery) -> Option<f64> { match query { TimerQuery::EarliestWindow => adapter::earliest_window_timer_at(plugins_untracked(self)), TimerQuery::AppHalfNext => app_half::next_timer_at() } }
    fn app_half_probe_idle(&self, app_now: f64, entry_epoch: u64, entry_store_gen: u64) -> (bool, Option<f64>) { app_half::probe_idle(self, app_now, entry_epoch, entry_store_gen) }
    fn build_started_record(&self, index: usize) -> Option<(String, Record)> { match ready() { Some(m) => (m.host_build_started_record)(self, index), None => None } }
    fn install_dormant_contribs(&self, index: usize, contribs: Contribs) -> String { match ready() { Some(m) => (m.host_install_dormant_contribs)(self, index, contribs), None => String::new() } }
    fn filter_pending_events(&self, events: VecDeque<ServerEvent>) -> Vec<ServerEvent> { match ready() { Some(m) => (m.host_filter_pending_events)(self, events), None => Vec::new() } }
    fn note_event(&self, event: ReadSideEffect) { if let Some(m) = ready() { (m.host_note_event)(self, event); } }
    fn adopt_asked_later(&mut self, asked: Vec<(String, Wait)>, tx: &mut Tx) -> bool { match ready() { Some(m) => (m.host_adopt_asked_later)(self, asked, tx), None => false } }
    fn run(&mut self, action: A<'_>) { if let Some(m) = ready() { (m.host_run)(self, action); } }
    fn run_bool(&mut self, action: BoolAction<'_>) -> bool { match ready() { Some(m) => (m.host_run_bool)(self, action), None => false } }
}
