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
    use std::cell::Cell;

    use rune::{KeepAwakeError, KeepAwakeGuard, Tracked};

    use super::KEEP_AWAKE;
    use crate::App;

    const REASON: &str = "OpenCode active sessions";

    /// Explicit lifecycle state machine for one window's system-only activity keep-awake lease.
    #[derive(Default)]
    enum HoldState {
        #[default]
        Idle,
        Held(KeepAwakeGuard),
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

    fn current_stamp(s: &App) -> KeepAwakeStamp {
        KeepAwakeStamp {
            live: s.live(),
            running: cell(&s.running),
            starts: cell(&s.queue.starts),
            inboxes: cell(&s.inboxes),
            requests: cell(&s.requests),
            checkout: cell(s.checkout.tracked()),
            parked_rpc: s.checkout.parked_browser_rpc_stamp(),
            browser_rpc_ver: s.kernel.slots.version(&crate::surfaces::browser::rpc::BROWSER_RPC),
        }
    }

    fn has_active_work(s: &App) -> bool {
        if !s.live() {
            return false;
        }
        if !Tracked::untracked(&s.running).is_empty()
            || !Tracked::untracked(&s.queue.starts).is_empty()
            || !Tracked::untracked(&s.requests).is_empty()
            || Tracked::untracked(&s.inboxes)
                .values()
                .any(|i| i.steering().next().is_some() || i.compaction.is_some())
        {
            return true;
        }
        if s.checkout.has_parked_active_work() {
            return true;
        }
        crate::surfaces::browser::rpc::has_active_rpc_work(s)
    }

    #[derive(Default)]
    pub struct ActivityKeepAwake {
        state: HoldState,
        stamp: Cell<Option<KeepAwakeStamp>>,
    }

    /// Synchronizes this window's system-only keep-awake / App Nap assertion against active
    /// sessions (active and parked servers) and active browser RPC work. O(1) stamp-gated on quiet
    /// frames; never triggers a UI redraw.
    pub fn poll(s: &mut App) -> bool {
        let cur = current_stamp(s);
        {
            let slot = s.kernel.slots.untracked(&KEEP_AWAKE);
            if matches!(slot.state, HoldState::Unsupported) || slot.stamp.get() == Some(cur) {
                return false;
            }
        }
        let active = has_active_work(s);
        let effect = {
            let slot = s.kernel.slots.untracked(&KEEP_AWAKE);
            slot.stamp.set(Some(cur));
            step_hold(&slot.state, HoldEvent::Sync { active })
        };
        match effect {
            HoldEffect::None => {}
            HoldEffect::Acquire => {
                let next = match KeepAwakeGuard::system(REASON) {
                    Ok(guard) => HoldState::Held(guard),
                    Err(KeepAwakeError::Unsupported(_)) => HoldState::Unsupported,
                    Err(_) => HoldState::Idle,
                };
                s.kernel.slots.get_mut(&KEEP_AWAKE).state = next;
            }
            HoldEffect::Release => {
                s.kernel.slots.get_mut(&KEEP_AWAKE).state = HoldState::Idle;
            }
        }
        false
    }

    /// Immediately releases any held keep-awake assertion when the window closes.
    pub fn on_close(s: &mut App) {
        let effect = {
            let slot = s.kernel.slots.untracked(&KEEP_AWAKE);
            slot.stamp.set(None);
            step_hold(&slot.state, HoldEvent::Close)
        };
        if effect == HoldEffect::Release {
            s.kernel.slots.get_mut(&KEEP_AWAKE).state = HoldState::Idle;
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