//! Safe `Copy` function-pointer hook table and unloaded `wasm32` fast paths for lazy
//! `#[rune::split("cold_pack")]` loading.
//!
//! Compiled strictly under `target_arch = "wasm32"` (this feature crate has no `build.rs`
//! `rustc-check-cfg` for `rune_wasm_split`). Native builds bypass this module completely.
//! `opencode-desktop` calls [`install_hooks`] synchronously on unsplit `wasm32` and exclusively
//! inside `#[rune::split("cold_pack")]` on split `wasm32` so active packing, `ColdPackInspector`,
//! cold-chunk unpacking, and `Transcript::prepare_pack_prefix` compression stay off Frame 0.

#![forbid(unsafe_code)]

use std::sync::OnceLock;
use std::sync::atomic::{AtomicBool, AtomicU8, Ordering};
use std::time::Duration;

use opencode_kit::model::Transcript;
use rune::Tx;
#[cfg(feature = "perf-monitor")]
use rune::time::Instant;

use super::cold_pack::{
    apply_driver_effect, cold_pack_wake_key, finish_cold_pack_phase, poll_cold_pack_impl,
    read_older_impl, read_toward_place_impl, unpack_all_cold_impl, unpack_cold_for_revert_impl,
};
use super::driver::{DriverEffect, DriverEvent, step_driver};
use super::host::{ColdPackHost, PackGuard, PageAction, SessionGuard, UnpackSync};
#[cfg(feature = "perf-monitor")]
use super::inspect::{ColdPackInspector, ColdPackTiming, TranscriptPackClass};
use super::{CHUNK_PACE, UNPACK_GRACE};

const STATE_IDLE: u8 = 0;
const STATE_LOADING: u8 = 1;
const STATE_READY: u8 = 2;
const STATE_FAILED: u8 = 3;

#[derive(Clone, Copy)]
pub(super) struct ColdPackHooks {
    unpack_all_cold: fn(&mut dyn ColdPackHost, &str) -> bool,
    unpack_cold_for_revert: fn(&mut dyn ColdPackHost, &str, &str) -> bool,
    read_toward_place: fn(&mut dyn ColdPackHost, &str, &mut Tx) -> bool,
    read_older: fn(&mut dyn ColdPackHost, &str, &mut Tx) -> bool,
    poll_cold_pack: fn(&mut dyn ColdPackHost, &mut Tx) -> bool,
    #[cfg(feature = "perf-monitor")]
    pub(super) inspector_capture: fn(&dyn ColdPackHost) -> ColdPackInspector<'_>,
    #[cfg(feature = "perf-monitor")]
    pub(super) inspector_timing: fn(&ColdPackInspector<'_>, Instant) -> ColdPackTiming,
    #[cfg(feature = "perf-monitor")]
    pub(super) inspector_classify_active:
        fn(&ColdPackInspector<'_>, &str, &Transcript, Instant) -> TranscriptPackClass,
}

static HOOKS: OnceLock<ColdPackHooks> = OnceLock::new();
static HOST_WAKE: OnceLock<fn()> = OnceLock::new();
static LOAD_STATE: AtomicU8 = AtomicU8::new(STATE_IDLE);
static LOAD_REQ: AtomicBool = AtomicBool::new(false);

#[cfg(feature = "perf-monitor")]
fn capture_hook(host: &dyn ColdPackHost) -> ColdPackInspector<'_> { ColdPackInspector::capture_impl(host) }
#[cfg(feature = "perf-monitor")]
fn timing_hook(inspector: &ColdPackInspector<'_>, now: Instant) -> ColdPackTiming { inspector.timing_impl(now) }
#[cfg(feature = "perf-monitor")]
fn classify_active_hook(
    inspector: &ColdPackInspector<'_>,
    sid: &str,
    t: &Transcript,
    now: Instant,
) -> TranscriptPackClass {
    inspector.classify_active_impl(sid, t, now)
}

fn build_hooks() -> ColdPackHooks {
    ColdPackHooks {
        unpack_all_cold: unpack_all_cold_impl,
        unpack_cold_for_revert: unpack_cold_for_revert_impl,
        read_toward_place: read_toward_place_impl,
        read_older: read_older_impl,
        poll_cold_pack: poll_cold_pack_impl,
        #[cfg(feature = "perf-monitor")]
        inspector_capture: capture_hook,
        #[cfg(feature = "perf-monitor")]
        inspector_timing: timing_hook,
        #[cfg(feature = "perf-monitor")]
        inspector_classify_active: classify_active_hook,
    }
}

/// Registers the host callback that wakes the split loader when `cold_pack` work becomes due.
pub fn register_wake(wake: fn()) { let _stored = HOST_WAKE.set(wake); }
/// True when an unloaded caller requested the `cold_pack` chunk and it has not been consumed.
#[inline] pub fn has_request() -> bool { LOAD_REQ.load(Ordering::Acquire) }
/// Consumes any pending `cold_pack` chunk load request.
#[inline] pub fn take_request() -> bool { LOAD_REQ.swap(false, Ordering::AcqRel) }
/// Records that the host split loader has started fetching `cold_pack`.
#[inline] pub fn mark_loading() { LOAD_STATE.store(STATE_LOADING, Ordering::Release); }
/// Records that the host split loader permanently settled failed after exhausting retries.
#[inline]
pub fn mark_failed() {
    LOAD_STATE.store(STATE_FAILED, Ordering::Release);
    LOAD_REQ.store(false, Ordering::Release);
}

/// Installs the live `ColdPackHooks` table (idempotent). Invoked only inside
/// `#[rune::split("cold_pack")]` on split `wasm32`, or during startup on unsplit `wasm32`.
pub fn install_hooks() {
    let _installed = HOOKS.get_or_init(build_hooks);
    LOAD_STATE.store(STATE_READY, Ordering::Release);
    LOAD_REQ.store(false, Ordering::Release);
}

#[inline] pub(super) fn hooks() -> Option<&'static ColdPackHooks> { HOOKS.get() }
#[inline] pub(super) fn is_loaded() -> bool { HOOKS.get().is_some() }

pub(super) fn request_load() {
    if HOOKS.get().is_some() || LOAD_STATE.load(Ordering::Acquire) != STATE_IDLE {
        return;
    }
    if !LOAD_REQ.swap(true, Ordering::AcqRel) && let Some(wake) = HOST_WAKE.get() {
        wake();
    }
}

fn defer_if_has_cold(host: &dyn ColdPackHost, id: &str) -> bool {
    let has_cold = host.refs().transcripts.get(id).is_some_and(Transcript::has_cold);
    if has_cold {
        request_load();
    }
    has_cold
}

pub(super) fn unpack_all_cold(host: &mut dyn ColdPackHost, id: &str) -> bool {
    if let Some(h) = hooks() { return (h.unpack_all_cold)(host, id); }
    defer_if_has_cold(host, id);
    false
}

pub(super) fn unpack_cold_for_revert(host: &mut dyn ColdPackHost, id: &str, boundary: &str) -> bool {
    if let Some(h) = hooks() { return (h.unpack_cold_for_revert)(host, id, boundary); }
    defer_if_has_cold(host, id);
    false
}

pub(super) fn read_toward_place(host: &mut dyn ColdPackHost, id: &str, tx: &mut Tx) -> bool {
    if let Some(h) = hooks() { return (h.read_toward_place)(host, id, tx); }
    if defer_if_has_cold(host, id) { return false; }
    if host.refs().ends.due(id) && host.session_guard(id, SessionGuard::ReturnHistoryExhausted) {
        host.page_action(id, PageAction::ForgetReturn, tx);
        tx.wake_after(Duration::ZERO);
        return true;
    }
    host.page_action(id, PageAction::RequestOlder, tx)
}

pub(super) fn read_older(host: &mut dyn ColdPackHost, id: &str, tx: &mut Tx) -> bool {
    if let Some(h) = hooks() { return (h.read_older)(host, id, tx); }
    if defer_if_has_cold(host, id) { return false; }
    host.page_action(id, PageAction::RequestOlder, tx)
}

pub(super) fn poll_cold_pack(host: &mut dyn ColdPackHost, tx: &mut Tx) -> bool {
    if let Some(h) = hooks() { return (h.poll_cold_pack)(host, tx); }
    if host.guard(PackGuard::OpeningOrTraceHeld) {
        if host.refs().driver.borrow().needs_deferred_retry() {
            tx.wake_after_key(cold_pack_wake_key(host.active_server()), CHUNK_PACE);
        }
        return false;
    }
    let fp = host.fingerprint();
    let Some(now) = host.refs().driver.borrow().poll_now(fp) else { return false };
    let wake_key = cold_pack_wake_key(host.active_server());
    let clear_cancel = matches!(
        step_driver(&mut host.refs().driver.borrow_mut().state, DriverEvent::ClearCancel, now),
        DriverEffect::CancelWake
    );
    if clear_cancel { tx.cancel_wake(wake_key); }
    if tx.input_waiting() {
        return finish_cold_pack_phase(host, wake_key, Some(now + CHUNK_PACE), fp, now, false, tx);
    }
    let pfp = fp.parked();
    if fp.transcripts_len == 0 || LOAD_STATE.load(Ordering::Acquire) == STATE_FAILED {
        let effect = {
            let refs = host.refs();
            let mut driver = refs.driver.borrow_mut();
            if fp.transcripts_len == 0 { driver.idle.clear(); }
            step_driver(&mut driver.state, DriverEvent::Completed { next_due: None, fp, parked_fp: pfp }, now)
        };
        apply_driver_effect(tx, wake_key, effect);
        host.sync_unpacked(now, UNPACK_GRACE, UnpackSync::Prune);
        return false;
    }
    let (any_due, next_due) = {
        let host: &dyn ColdPackHost = host;
        let refs = host.refs();
        let active_id = refs.active_session;
        let active_busy = active_id.is_some_and(|aid| {
            refs.running.contains(aid)
                || host.session_guard(aid, SessionGuard::HasPendingStart)
                || refs.transcripts.get(aid).is_some_and(Transcript::busy)
        });
        let active_eligible =
            !active_busy && active_id.is_some_and(|aid| refs.ends.at_end(aid) && !refs.ends.due(aid));
        let mut driver = refs.driver.borrow_mut();
        driver.sync_idle(refs.transcripts, active_id, active_busy, now);
        driver.unloaded_cooldown(refs.transcripts, active_id, active_eligible, now)
    };
    if any_due {
        request_load();
        let effect = host.refs().driver.borrow_mut().enter_awaiting_split(fp, pfp);
        apply_driver_effect(tx, wake_key, effect);
        return false;
    }
    finish_cold_pack_phase(host, wake_key, next_due, fp, now, false, tx)
}
