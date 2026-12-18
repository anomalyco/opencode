//! Deferred scheduling for `windows.persist` off busy/interactive frames.
//!
//! Keeps tear-out drag cancellation, Inbox drop-strip clearing, and lock-free atomic-guarded
//! `reopen::poll` / `reopen::poll_asked` synchronous every tick so completed reopens are never
//! stranded, while gating storage and OS persistence (`PlacementSaveEvent::Poll`,
//! `knobs::persist`, `poll_taskbar`, `jump_list::poll`, one-shot prompt history hydration, and
//! AppKit frame autosave) on `!host.is_persist_frame_busy()` with a bounded trailing wake
//! (`WINDOWS_PERSIST_WAKE_KEY`, 120 ms quiet settle, 5 s hard cap) and unconditional flush on
//! hide, rest, close, and quit.

#![forbid(unsafe_code)]

use rune::{Tx, WakeKey};

use super::host::WindowsHost;

const SETTLE_SECS: f64 = 0.120;
const MAX_WAIT_SECS: f64 = 5.0;
const DUE_EPS_SECS: f64 = 1e-4;
/// Replaceable, cancellable per-window wake key for deferred `windows.persist` (`"win_prst"`).
const WINDOWS_PERSIST_WAKE_KEY: WakeKey = WakeKey::new(0x7769_6e5f_7072_7374);

/// Explicit state machine for deferring `windows.persist` off busy/interactive frames.
/// Stored in an untracked `Cell` slot so arming or clearing deferrals never bumps `Tracked`.
#[derive(Clone, Copy, Default, PartialEq)]
pub enum PersistDefer {
    #[default]
    Idle,
    Deferred { first_deferred: f64, wake_armed: f64 },
}

enum PersistDeferEvent {
    Poll { now: f64, busy: bool },
    Flush,
}

#[derive(Clone, Copy, PartialEq)]
enum PersistDeferEffect {
    Run { cancel_wake: bool },
    Skip,
    WakeAt(f64),
}

impl PersistDefer {
    fn step(&mut self, event: PersistDeferEvent) -> PersistDeferEffect {
        match (*self, event) {
            (Self::Idle, PersistDeferEvent::Flush) | (Self::Idle, PersistDeferEvent::Poll { busy: false, .. }) => {
                PersistDeferEffect::Run { cancel_wake: false }
            }
            (Self::Deferred { .. }, PersistDeferEvent::Flush)
            | (Self::Deferred { .. }, PersistDeferEvent::Poll { busy: false, .. }) => {
                *self = Self::Idle;
                PersistDeferEffect::Run { cancel_wake: true }
            }
            (cur, PersistDeferEvent::Poll { now, busy: true }) if !now.is_finite() => {
                *self = Self::Idle;
                PersistDeferEffect::Run { cancel_wake: !matches!(cur, Self::Idle) }
            }
            (Self::Idle, PersistDeferEvent::Poll { now, busy: true }) => {
                let due = now + SETTLE_SECS;
                *self = Self::Deferred { first_deferred: now, wake_armed: due };
                PersistDeferEffect::WakeAt(due)
            }
            (Self::Deferred { first_deferred, wake_armed }, PersistDeferEvent::Poll { now, busy: true }) => {
                let origin = first_deferred.min(now);
                let hard_cap = origin + MAX_WAIT_SECS;
                if now + DUE_EPS_SECS >= hard_cap {
                    *self = Self::Idle;
                    return PersistDeferEffect::Run { cancel_wake: true };
                }
                let next_due = (now + SETTLE_SECS).min(hard_cap);
                if wake_armed > now + DUE_EPS_SECS && wake_armed <= next_due + DUE_EPS_SECS {
                    *self = Self::Deferred { first_deferred: origin, wake_armed };
                    PersistDeferEffect::Skip
                } else {
                    *self = Self::Deferred { first_deferred: origin, wake_armed: next_due };
                    PersistDeferEffect::WakeAt(next_due)
                }
            }
        }
    }
}

fn apply_defer_effect(effect: PersistDeferEffect, tx: Option<&mut Tx>) -> bool {
    match effect {
        PersistDeferEffect::Run { cancel_wake } => {
            if cancel_wake && let Some(tx) = tx { tx.cancel_wake(WINDOWS_PERSIST_WAKE_KEY); }
            true
        }
        PersistDeferEffect::Skip => false,
        PersistDeferEffect::WakeAt(at) => {
            if let Some(tx) = tx { tx.wake_at_key(WINDOWS_PERSIST_WAKE_KEY, at); }
            false
        }
    }
}

/// Scheduled `windows.persist` system body (`stage::PERSIST_FLUSH`, after `restore.persist`).
pub(super) fn poll(host: &mut dyn WindowsHost, now: f64, tx: &mut Tx) -> bool {
    if !host.persists() {
        return false;
    }
    // Atomic-guarded fast path (zero mutex locks on steady frames): keep completed window reopens
    // synchronous so a window already removed from `rune.closedWindows` is never stranded.
    #[cfg(not(target_arch = "wasm32"))]
    {
        host.poll_window_sync();
        super::reopen_impl::poll(host);
        super::reopen_impl::poll_asked(host);
    }
    let busy = host.is_persist_frame_busy();
    let effect = if let Some(slot) = host.persist_defer_cell(true) {
        let mut state = slot.get();
        let effect = state.step(PersistDeferEvent::Poll { now, busy });
        slot.set(state);
        effect
    } else {
        PersistDeferEffect::Run { cancel_wake: false }
    };
    if !apply_defer_effect(effect, Some(tx)) {
        return false;
    }
    #[cfg(not(target_arch = "wasm32"))]
    super::persistence::poll_placement_save(host, now, tx);
    host.flush_host_persistence();
    false
}

/// Flushes deferred `knobs::persist`, drains any queued window reopens when not quitting, and
/// cancels any armed `WINDOWS_PERSIST_WAKE_KEY` on hide/rest (`tx = Some`) or close/quit (`tx = None`).
pub(super) fn flush_deferred(host: &dyn WindowsHost, tx: Option<&mut Tx>) {
    if let Some(slot) = host.persist_defer_cell(false) {
        let mut state = slot.get();
        let effect = state.step(PersistDeferEvent::Flush);
        slot.set(state);
        let _ = apply_defer_effect(effect, tx);
    }
    if host.persists() {
        #[cfg(not(target_arch = "wasm32"))]
        if !rune::quitting() {
            super::reopen_impl::poll(host);
            super::reopen_impl::poll_asked(host);
        }
        host.persist_knobs();
    }
}
