//! Shared host-bridge wiring for `turn_notices` (`session_view::compaction`) and `status_toasts`
//! (`opencode_ui::toast::split`) inside the split `wasm32` `composer_guards` chunk.
//!
//! The toast hook installer is intentionally not referenced here: `load_composer_guards_module`
//! (`#[rune::split("composer_guards")]`) captures the chunk-resident installer via
//! [`register_toast_installer`] so `app_bg.wasm` keeps no static edge into toast view or state.

#![deny(unsafe_code)]

use std::any::Any;
use std::cell::RefCell;
use std::sync::{Arc, OnceLock};

use opencode_ui::toast;
use rune::{Tracked, Tx, Waker};
use session_view::compaction::{self, TurnNoticesLoadState};

use super::ComposerGuardsSplit;
use crate::App;
use crate::surfaces::split::hook_driver::{invalidate_instant, reload_or_toast};
use crate::surfaces::split::{LoadPhase, reload_browser_page, slot_failed_stale, toast_load_failure, wake_app};

const TURN_NOTICES_SURFACE: &str = "turn notices";
static TOAST_INSTALLER: OnceLock<fn(&mut App, f64)> = OnceLock::new();

#[derive(Default)]
enum BridgeHost {
    #[default]
    Pending,
    Open(Waker),
    /// Active while emitting a `composer_guards` failure toast so the self-triggered toast retry
    /// request cannot synchronously re-enter `poll` and loop on a transient failure.
    Suppressing(Waker),
    Closed,
}

thread_local! {
    static BRIDGE_HOST: RefCell<BridgeHost> = const { RefCell::new(BridgeHost::Pending) };
}

/// Mirrored lifecycle snapshot for both hook bridges hosted by `composer_guards`.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum BridgeState { Idle, Loading, Ready, Failed { stale: bool } }

impl BridgeState {
    const fn into_notices(self) -> TurnNoticesLoadState {
        match self {
            Self::Idle => TurnNoticesLoadState::Idle,
            Self::Loading => TurnNoticesLoadState::Loading,
            Self::Ready => TurnNoticesLoadState::Ready,
            Self::Failed { stale } => TurnNoticesLoadState::Failed { stale },
        }
    }
}

/// Combined load or retry demand collected from both host bridges on a poll tick.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum BridgeDemand { None, Load, BackgroundRetry, ExplicitRetry }

impl BridgeDemand {
    #[inline]
    pub(super) const fn is_active(self) -> bool { !matches!(self, Self::None) }

    const fn merge(self, other: Self) -> Self {
        match (self, other) {
            (Self::ExplicitRetry, _) | (_, Self::ExplicitRetry) => Self::ExplicitRetry,
            (Self::BackgroundRetry, _) | (_, Self::BackgroundRetry) => Self::BackgroundRetry,
            (Self::Load, _) | (_, Self::Load) => Self::Load,
            (Self::None, Self::None) => Self::None,
        }
    }
}

/// Controls whether [`take_demand`] checks `s.toast` for queued unloaded toasts without an
/// explicit bridge request (only valid while the shared slot is `Idle` and unfailed).
#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum ToastProbe { Skip, IfIdleUnfailed }
#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum SlotActivity { Quiet, Pending }
#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum CloseReset { KeepState, ResetIdle }
#[derive(Clone, Copy)]
pub(super) enum FailureNotice { Silent, Emit(&'static str) }
#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum StepChange { Unchanged, Changed }
#[derive(Clone, Copy, PartialEq, Eq)]
enum HostGuard { Unchanged, Restored }

/// Stores the chunk-resident toast hook installer captured by `load_composer_guards_module`.
pub(super) fn register_toast_installer(install: fn(&mut App, f64)) {
    let _discarded = TOAST_INSTALLER.set(install);
}

pub(super) fn is_closed() -> bool {
    BRIDGE_HOST.with(|cell| matches!(&*cell.borrow(), BridgeHost::Closed))
}

fn has_toasts(s: &App) -> bool { !Tracked::untracked(&s.toast).stack.entries().is_empty() }
pub(super) fn has_unloaded_toasts(s: &App) -> bool { !toast::split::is_ready() && has_toasts(s) }
pub(super) fn has_pending_request() -> bool { compaction::has_request() || toast::split::has_request() }

fn wake_from_bridge() {
    let wake = BRIDGE_HOST.with(|cell| match &*cell.borrow() {
        BridgeHost::Open(waker) => Some(Arc::clone(waker)),
        BridgeHost::Pending | BridgeHost::Suppressing(_) | BridgeHost::Closed => None,
    });
    if let Some(wake) = wake { wake(); }
}

fn reload_page() { let _discarded = reload_browser_page(); }

fn reload_turn_notices(host: &mut dyn Any) {
    mirror_toast_state(BridgeState::Failed { stale: true });
    reload_or_toast(host, TURN_NOTICES_SURFACE);
}

pub(super) fn bridge_state(st: &ComposerGuardsSplit) -> BridgeState {
    if st.phase == LoadPhase::Initialized { return BridgeState::Ready; }
    if let Some(stale) = slot_failed_stale(&st.slot) && (!st.phase.is_requested() || stale) {
        return BridgeState::Failed { stale };
    }
    match st.phase {
        LoadPhase::Idle => BridgeState::Idle,
        LoadPhase::Requested { .. } => BridgeState::Loading,
        LoadPhase::Initialized => BridgeState::Ready,
        LoadPhase::Failed { stale } => BridgeState::Failed { stale },
    }
}

fn mirror_toast_state(state: BridgeState) {
    if toast::split::is_ready() {
        toast::split::set_load_state(toast::split::LoadState::Ready);
        return;
    }
    let next = match state {
        BridgeState::Idle => toast::split::LoadState::Idle,
        BridgeState::Loading => toast::split::LoadState::Loading,
        // Wait for `on_ready` to run the captured installer so hooks install before `Ready`.
        BridgeState::Ready => return,
        BridgeState::Failed { stale } => toast::split::LoadState::Failed { stale },
    };
    toast::split::set_load_state(next);
}

pub(super) fn sync_state(state: BridgeState) {
    compaction::set_load_state(state.into_notices());
    mirror_toast_state(state);
}

pub(super) fn setup(s: &App, schedule: Waker, state: BridgeState, activity: SlotActivity) {
    BRIDGE_HOST.with(|cell| *cell.borrow_mut() = BridgeHost::Open(Arc::clone(&schedule)));
    compaction::register_host(wake_from_bridge, reload_turn_notices);
    toast::split::register_wake(wake_from_bridge);
    toast::split::register_reload(reload_page);
    if state != BridgeState::Idle {
        compaction::set_load_state(state.into_notices());
        if !matches!(state, BridgeState::Failed { .. }) || !toast::split::has_request() {
            mirror_toast_state(state);
        }
    }
    if state == BridgeState::Ready {
        if compaction::has_request() { let _discarded = compaction::take_requests(); }
        if toast::split::has_request() { let _discarded = toast::split::take_requests(); }
        return;
    }
    if activity == SlotActivity::Pending || has_pending_request() || (state == BridgeState::Idle && has_unloaded_toasts(s)) {
        schedule();
    }
}

pub(super) fn close(reset: CloseReset) {
    BRIDGE_HOST.with(|cell| *cell.borrow_mut() = BridgeHost::Closed);
    let _discarded_notices = compaction::take_requests();
    let _discarded_toasts = toast::split::take_requests();
    if reset == CloseReset::ResetIdle {
        let _discarded_notices_rendered = compaction::take_any_rendered();
        let _discarded_toasts_rendered = toast::split::take_deferred_rendered();
        compaction::set_load_state(TurnNoticesLoadState::Idle);
        if !toast::split::is_ready() { toast::split::set_load_state(toast::split::LoadState::Idle); }
    }
}

const fn request_to_demand((load, retry): (bool, bool), retry_kind: BridgeDemand) -> BridgeDemand {
    if retry { retry_kind } else if load { BridgeDemand::Load } else { BridgeDemand::None }
}

pub(super) fn take_demand(s: &App, probe: ToastProbe) -> BridgeDemand {
    let closed = is_closed();
    let notices = if compaction::has_request() {
        let req = compaction::take_requests();
        if closed { BridgeDemand::None } else { request_to_demand(req, BridgeDemand::ExplicitRetry) }
    } else {
        BridgeDemand::None
    };
    let toasts = if toast::split::has_request() {
        let req = toast::split::take_requests();
        if closed || toast::split::is_ready() { BridgeDemand::None } else { request_to_demand(req, BridgeDemand::BackgroundRetry) }
    } else if !closed && probe == ToastProbe::IfIdleUnfailed && has_unloaded_toasts(s) {
        BridgeDemand::Load
    } else {
        BridgeDemand::None
    };
    notices.merge(toasts)
}

/// Mirrors `Failed { stale }` into the toast bridge before calling `toast_load_failure` so the
/// fallback overlay renders immediately without deadlocking on the unloaded `composer_guards`
/// chunk. For transient failures, suppresses and discards the self-triggered toast retry request.
pub(super) fn emit_failure_toast(s: &mut App, surface: &str, stale: bool) {
    mirror_toast_state(BridgeState::Failed { stale });
    if stale || toast::split::is_ready() {
        toast_load_failure(s, surface, stale);
        return;
    }
    let guard = BRIDGE_HOST.with(|cell| {
        let mut slot = cell.borrow_mut();
        match std::mem::take(&mut *slot) {
            BridgeHost::Open(waker) => { *slot = BridgeHost::Suppressing(waker); HostGuard::Restored }
            other => { *slot = other; HostGuard::Unchanged }
        }
    });
    toast_load_failure(s, surface, false);
    let _discarded = toast::split::take_requests();
    toast::split::set_load_state(toast::split::LoadState::Failed { stale: false });
    if guard == HostGuard::Restored {
        BRIDGE_HOST.with(|cell| {
            let mut slot = cell.borrow_mut();
            match std::mem::take(&mut *slot) {
                BridgeHost::Suppressing(waker) => *slot = BridgeHost::Open(waker),
                other => *slot = other,
            }
        });
    }
}

pub(super) fn on_failed(s: &mut App, tx: &mut Tx, stale: bool, notice: FailureNotice, changed: StepChange) {
    mirror_toast_state(BridgeState::Failed { stale });
    let emitted = match notice {
        FailureNotice::Silent => false,
        FailureNotice::Emit(surface) => { emit_failure_toast(s, surface, stale); true }
    };
    if (changed == StepChange::Changed || emitted) && (toast::split::take_deferred_rendered() || has_toasts(s)) {
        Tracked::touch(&s.toast);
        tx.invalidate_memos_by_prefix("");
    }
}

pub(super) fn on_ready(s: &mut App, tx: &mut Tx) {
    if compaction::has_request() { let _discarded = compaction::take_requests(); }
    let notices_rendered = compaction::take_any_rendered();
    if toast::split::has_request() { let _discarded = toast::split::take_requests(); }
    let done_now = tx.clock();
    if !toast::split::is_ready() && let Some(install_hooks) = TOAST_INSTALLER.get().copied() {
        install_hooks(s, done_now);
    }
    let deferred = toast::split::take_deferred_rendered();
    let polled = crate::status_toast::poll(s, done_now, tx);
    let refresh_toast = deferred || polled || has_toasts(s);
    if refresh_toast { Tracked::touch(&s.toast); }
    if notices_rendered { invalidate_instant(tx); } else if refresh_toast { tx.invalidate_memos_by_prefix(""); }
    if notices_rendered || refresh_toast { wake_app(s); }
}
