//! System-only background-activity keep-awake & macOS App Nap assertion while local active
//! sessions or local browser RPC work are running.
//!
//! Only sessions executing on this machine (the built-in local sidecar, an HTTP entry targeting
//! that same local loopback endpoint, or a Windows WSL distro server) acquire the assertion;
//! remote HTTP and SSH-tunneled servers continue executing independently when the client sleeps.
//! Active browser RPC work still holds the assertion because those commands run in this window's
//! local embedded browser.
//!
//! Uses [`rune::KeepAwakeGuard::system`] (`KeepAwakeScope::System`), NEVER [`rune::Tx::set_keep_awake`]
//! or [`rune::KeepAwakeGuard::display`]:
//! - `Tx::set_keep_awake` / `KeepAwakeGuard::display` acquires `kIOPMAssertionTypePreventUserIdleDisplaySleep`
//!   on macOS (`ES_DISPLAY_REQUIRED` on Windows), which blocks display sleep.
//! - `KeepAwakeGuard::system` acquires `kIOPMAssertionTypePreventUserIdleSystemSleep` on macOS
//!   (`ES_CONTINUOUS | ES_SYSTEM_REQUIRED` without `ES_DISPLAY_REQUIRED` on Windows; `systemd-logind`
//!   `"sleep"` / XDG portal suspend-only on Linux), allowing the display to dim, turn off, and lock
//!   normally while preventing macOS App Nap and idle system sleep while local agents or browser RPC
//!   commands are actively running.
//!
//! Releases the guard immediately as soon as all local active runs and browser RPC work settle to
//! idle (or when the window closes) so battery is never drained at rest. Multiple windows refcount
//! independent system guards cleanly via OS/Rune assertion refcounting.

#![forbid(unsafe_code)]

use opencode_kernel::Slot;

pub static KEEP_AWAKE: Slot<ActivityKeepAwake> = Slot::new();

#[cfg(not(target_arch = "wasm32"))]
mod imp {
    use std::cell::{Cell, RefCell};

    use opencode_kit::servers::ServerKey;
    use rune::{KeepAwakeError, KeepAwakeGuard, Tracked};

    use super::KEEP_AWAKE;
    use crate::{App, Source};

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
        active_local: bool,
        local_server_ver: u64,
        sidecar_stamp: u64,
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

    /// Whether `(key, source)` executes on this machine: the built-in local sidecar (when enabled
    /// and on loopback), an HTTP entry matching that same loopback endpoint (`Server::is_local`),
    /// or—on Windows—a WSL distro server hosted on loopback. Remote HTTP servers and SSH-tunneled
    /// plugins (loopback forward with `remote_files = true`) return `false`.
    #[inline]
    fn is_local_server(key: &ServerKey, source: &Source) -> bool {
        let Source::Live { server, .. } = source else {
            return false;
        };
        if key.is_sidecar() {
            return crate::servers::runtime::is_local_sidecar(key) && server.is_local();
        }
        if server.is_local() {
            return true;
        }
        #[cfg(target_os = "windows")]
        if key.as_str().starts_with("wsl:")
            && opencode_kit::servers::loopback_origin(&server.base).is_some()
        {
            return true;
        }
        false
    }

    fn is_key_local(s: &App, key: &ServerKey, active_local: bool) -> bool {
        if key == s.checkout.active_untracked() {
            return active_local;
        }
        if let Some(local) = s
            .checkout
            .with_parked_source(key, |src| is_local_server(key, src))
        {
            return local;
        }
        if key.is_sidecar() {
            return crate::servers::runtime::is_local_sidecar(key);
        }
        #[cfg(target_os = "windows")]
        if key.as_str().starts_with("wsl:") {
            return true;
        }
        false
    }

    #[inline]
    fn active_state_untracked(s: &App) -> (bool, bool) {
        let source = Tracked::untracked(&s.source);
        let live = matches!(*source, Source::Live { .. });
        let local = live && is_local_server(s.checkout.active_untracked(), source);
        (live, local)
    }

    fn current_stamp(s: &App, live: bool, active_local: bool) -> KeepAwakeStamp {
        if !live {
            return KeepAwakeStamp {
                live: false,
                active_local: false,
                local_server_ver: 0,
                sidecar_stamp: 0,
                running: (0, 0),
                starts: (0, 0),
                inboxes: (0, 0),
                requests: (0, 0),
                checkout: (0, 0),
                parked_rpc: 0,
                browser_rpc_ver: 0,
            };
        }
        let (running, inboxes, requests) = if active_local {
            (cell(&s.running), cell(&s.inboxes), cell(&s.requests))
        } else {
            ((0, 0), (0, 0), (0, 0))
        };
        KeepAwakeStamp {
            live: true,
            active_local,
            local_server_ver: crate::servers::local_server_version(),
            sidecar_stamp: crate::servers::runtime::sidecar_stamp(),
            running,
            starts: cell(&s.queue.starts),
            inboxes,
            requests,
            checkout: cell(s.checkout.tracked()),
            parked_rpc: s.checkout.parked_browser_rpc_stamp(),
            browser_rpc_ver: s.kernel.slots.version(&crate::surfaces::browser::rpc::BROWSER_RPC),
        }
    }

    fn has_active_work(s: &App, live: bool, active_local: bool) -> bool {
        if !live {
            return false;
        }
        if active_local
            && (!Tracked::untracked(&s.running).is_empty()
                || !Tracked::untracked(&s.requests).is_empty()
                || Tracked::untracked(&s.inboxes)
                    .values()
                    .any(|i| i.steering().next().is_some() || i.compaction.is_some()))
        {
            return true;
        }
        if Tracked::untracked(&s.queue.starts)
            .has_any_matching(|key| is_key_local(s, key, active_local))
        {
            return true;
        }
        if s.checkout.has_parked_active_work_where(is_local_server) {
            return true;
        }
        crate::surfaces::browser::rpc::has_active_rpc_work(s)
    }

    #[derive(Default)]
    pub struct ActivityKeepAwake {
        state: RefCell<HoldState>,
        stamp: Cell<Option<KeepAwakeStamp>>,
    }

    /// Synchronizes this window's system-only keep-awake / App Nap assertion against active local
    /// sessions (active and parked servers running on this machine) and active browser RPC work.
    /// O(1) stamp-gated on quiet frames; never triggers a UI redraw or bumps `Tracked` mutation
    /// epochs.
    pub fn poll(s: &mut App) -> bool {
        let slot = s.kernel.slots.untracked(&KEEP_AWAKE);
        if matches!(*slot.state.borrow(), HoldState::Unsupported) {
            return false;
        }
        let (live, active_local) = active_state_untracked(s);
        if live
            && active_local
            && matches!(*slot.state.borrow(), HoldState::Held(_))
            && !Tracked::untracked(&s.running).is_empty()
        {
            return false;
        }
        let cur = current_stamp(s, live, active_local);
        if slot.stamp.get() == Some(cur) {
            return false;
        }
        let active = has_active_work(s, live, active_local);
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