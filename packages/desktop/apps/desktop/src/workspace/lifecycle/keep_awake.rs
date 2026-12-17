//! System-only background-activity keep-awake & macOS App Nap assertion while active sessions or
//! browser RPC work are running.
//!
//! Uses [`rune::KeepAwakeGuard::system`] (`KeepAwakeScope::System`), NEVER [`rune::Tx::set_keep_awake`]
//! or [`rune::KeepAwakeGuard::display`]:
//! - `Tx::set_keep_awake` / `KeepAwakeGuard::display` acquires `kIOPMAssertionTypePreventUserIdleDisplaySleep`
//!   on macOS (`ES_DISPLAY_REQUIRED` on Windows), which blocks display sleep.
//! - `KeepAwakeGuard::system` acquires `kIOPMAssertionTypePreventUserIdleSystemSleep` on macOS
//!   (`ES_CONTINUOUS | ES_SYSTEM_REQUIRED` without `ES_DISPLAY_REQUIRED` on Windows; `systemd-logind`
//!   `"sleep"` / XDG portal suspend-only on Linux), allowing the display to dim, turn off, and lock
//!   normally while preventing macOS App Nap and idle system sleep while agents or browser RPC
//!   commands are actively running.
//!
//! Releases the guard immediately as soon as all active runs and browser RPC work settle to idle
//! (or when the window closes) so battery is never drained at rest. Multiple windows refcount
//! independent system guards cleanly via OS/Rune assertion refcounting.

#![forbid(unsafe_code)]

use opencode_kernel::Slot;

pub static KEEP_AWAKE: Slot<ActivityKeepAwake> = Slot::new();

#[cfg(not(target_arch = "wasm32"))]
mod imp {
    use std::cell::{Cell, RefCell};

    use rune::{KeepAwakeError, KeepAwakeGuard, Tracked};

    use super::KEEP_AWAKE;
    use crate::App;

    const REASON: &str = "OpenCode active sessions";

    /// Explicit lifecycle state machine for one window's system-only activity keep-awake lease.
    #[derive(Default)]
    enum HoldState {
        #[default]
        Idle,
        Held(#[allow(dead_code)] KeepAwakeGuard),
        /// Platform lacks a `KeepAwakeScope::System` backend; do not retry every poll.
        Unsupported,
    }

    #[derive(Clone, Copy, Debug, PartialEq, Eq)]
    enum HoldEvent {
        Sync { active: bool },
        Close,
    }

    #[derive(Clone, Copy, Debug, PartialEq, Eq)]
    enum HoldEffect {
        None,
        Acquire,
        Release,
    }

    fn step_hold(state: &HoldState, event: HoldEvent) -> HoldEffect {
        match (state, event) {
            (HoldState::Unsupported, _) => HoldEffect::None,
            (HoldState::Idle, HoldEvent::Sync { active: true }) => HoldEffect::Acquire,
            (HoldState::Held(_), HoldEvent::Sync { active: false } | HoldEvent::Close) => HoldEffect::Release,
            _ => HoldEffect::None,
        }
    }

    #[derive(Clone, Copy, PartialEq, Eq)]
    struct KeepAwakeStamp {
        live: bool,
        running: (u64, u64),
        starts: (u64, u64),
        stops: (u64, u64),
        sessions: (u64, u64),
        inboxes: (u64, u64),
        requests: (u64, u64),
        checkout: (u64, u64),
        parked_rpc: u64,
        browser_rpc_ver: u64,
    }

    #[inline]
    fn cell<T>(t: &Tracked<T>) -> (u64, u64) {
        (Tracked::id(t), Tracked::version(t))
    }

    #[inline]
    fn is_live_untracked(s: &App) -> bool {
        matches!(*Tracked::untracked(&s.source), crate::Source::Live { .. })
    }

    fn current_stamp(s: &App, live: bool) -> KeepAwakeStamp {
        if !live {
            return KeepAwakeStamp {
                live: false,
                running: (0, 0),
                starts: (0, 0),
                stops: (0, 0),
                sessions: (0, 0),
                inboxes: (0, 0),
                requests: (0, 0),
                checkout: (0, 0),
                parked_rpc: 0,
                browser_rpc_ver: 0,
            };
        }
        KeepAwakeStamp {
            live: true,
            running: cell(&s.running),
            starts: cell(&s.queue.starts),
            stops: cell(&s.stops),
            sessions: crate::session_cost::sessions_structural_version(s),
            inboxes: cell(&s.inboxes),
            requests: cell(&s.requests),
            checkout: cell(s.checkout.tracked()),
            parked_rpc: s.checkout.parked_browser_rpc_stamp(),
            browser_rpc_ver: s.kernel.slots.version(&crate::surfaces::browser::rpc::BROWSER_RPC),
        }
    }

    fn has_active_work(s: &App, live: bool) -> bool {
        if !live {
            return false;
        }
        if !Tracked::untracked(&s.running).is_empty()
            || !Tracked::untracked(&s.queue.starts).is_empty()
            || !Tracked::untracked(&s.requests).is_empty()
            || Tracked::untracked(&s.inboxes).keys().any(|id| crate::session::meta::status::inbox_active_for_untracked(s, id))
        {
            return true;
        }
        if s.checkout.has_parked_active_work(s) {
            return true;
        }
        crate::surfaces::browser::rpc::has_active_rpc_work(s)
    }

    #[derive(Default)]
    pub struct ActivityKeepAwake {
        state: RefCell<HoldState>,
        stamp: Cell<Option<KeepAwakeStamp>>,
    }

    /// Synchronizes this window's system-only keep-awake / App Nap assertion against active
    /// sessions (active and parked servers) and active browser RPC work. O(1) stamp-gated on quiet
    /// frames; never triggers a UI redraw or bumps `Tracked` mutation epochs.
    pub fn poll(s: &mut App) -> bool {
        let slot = s.kernel.slots.untracked(&KEEP_AWAKE);
        let live = is_live_untracked(s);
        {
            let state = slot.state.borrow();
            if matches!(*state, HoldState::Unsupported) {
                return false;
            }
            if live && matches!(*state, HoldState::Held(_)) && !Tracked::untracked(&s.running).is_empty() {
                return false;
            }
        }
        let cur = current_stamp(s, live);
        if slot.stamp.get() == Some(cur) {
            return false;
        }
        let active = has_active_work(s, live);
        slot.stamp.set(Some(cur));
        let effect = step_hold(&slot.state.borrow(), HoldEvent::Sync { active });
        match effect {
            HoldEffect::None => {}
            HoldEffect::Acquire => {
                let next = match KeepAwakeGuard::system(REASON) {
                    Ok(guard) => HoldState::Held(guard),
                    Err(KeepAwakeError::Unsupported(_)) => HoldState::Unsupported,
                    Err(_) => HoldState::Idle,
                };
                *slot.state.borrow_mut() = next;
            }
            HoldEffect::Release => {
                *slot.state.borrow_mut() = HoldState::Idle;
            }
        }
        false
    }

    /// Immediately releases any held keep-awake assertion when the window closes.
    pub fn on_close(s: &mut App) {
        let slot = s.kernel.slots.untracked(&KEEP_AWAKE);
        slot.stamp.set(None);
        let effect = step_hold(&slot.state.borrow(), HoldEvent::Close);
        if effect == HoldEffect::Release {
            *slot.state.borrow_mut() = HoldState::Idle;
        }
    }
}

#[cfg(target_arch = "wasm32")]
mod imp {
    use crate::App;

    #[derive(Default)]
    pub struct ActivityKeepAwake;

    pub fn poll(_: &mut App) -> bool { false }
    pub fn on_close(_: &mut App) {}
}

pub use imp::{ActivityKeepAwake, on_close, poll};