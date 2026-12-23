//! System-only background-activity keep-awake & macOS App Nap assertion while local active
//! sessions or local browser RPC work are running.
//!
//! Only sessions executing on this machine (the built-in local sidecar, an independent direct HTTP
//! server bound to loopback such as a local `opencode serve` on another port, or a Windows WSL
//! distro server) acquire the assertion; remote HTTP servers and managed/remote plugin servers
//! (such as `ssh:` loopback tunnels) continue executing independently when the client sleeps.
//! Manual `ssh -L` port forwards on loopback cannot be distinguished from local processes without
//! a server-side execution-locality field and are therefore treated as local.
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
//! Sessions blocked on a pending human permission or form request (such as an unanswered
//! `question`), stray `"global"` MCP elicitation prompts, and servers whose link is in a terminal
//! unreachable state (`Offline`, `SignedOut`, `Incompatible`, `Intercepted`) do not hold the
//! guard, while independent running background subagents still do.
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
    use std::collections::{HashMap, HashSet};

    use opencode_kit::model::Inbox;
    use opencode_kit::servers::ServerKey;
    use opencode_kit::servers::link::Link;
    use opencode_servers::ServerConn;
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
        runtime_ver: u64,
        running: (u64, u64),
        starts: (u64, u64),
        inboxes: (u64, u64),
        requests: (u64, u64),
        checkout: (u64, u64),
        server_links: (u64, u64),
        parked_rpc: u64,
        browser_rpc_ver: u64,
    }

    #[inline]
    fn cell<T>(t: &Tracked<T>) -> (u64, u64) {
        (Tracked::id(t), Tracked::version(t))
    }

    /// Whether `url` is an `http`/`https` URL targeting a loopback host (`localhost`,
    /// `*.localhost`, `127.0.0.0/8`, `[::1]`, or IPv4-mapped loopback via
    /// [`browser_policy::loopback_host`]).
    #[inline]
    fn is_loopback_url(url: &str) -> bool {
        let Ok(parsed) = url::Url::parse(url.trim()) else {
            return false;
        };
        matches!(parsed.scheme(), "http" | "https")
            && parsed.host_str().is_some_and(browser_policy::loopback_host)
    }

    /// Whether the primary (`"sidecar"`) slot is enabled and currently targets a loopback endpoint.
    fn is_local_sidecar_slot(key: &ServerKey) -> bool {
        !crate::servers::local_server_disabled()
            && (crate::servers::runtime::is_local_sidecar(key)
                || crate::servers::runtime::with_runtime_listed(|_, sidecar| {
                    sidecar.is_none_or(|own| own.is_local() || is_loopback_url(&own.base))
                }))
    }

    /// Whether `key` names a direct HTTP server (not the sidecar and not a managed/plugin server
    /// such as `ssh:<id>`). Prefers the runtime's listed [`ServerConn`] variant so plugin entries
    /// cannot masquerade as HTTP entries, falling back to normalized `http://`/`https://` syntax
    /// when unlisted.
    fn is_direct_http_key(key: &ServerKey) -> bool {
        crate::servers::runtime::with_runtime_listed(|listed, _| {
            listed
                .iter()
                .find(|entry| &entry.key == key)
                .map(|entry| matches!(entry.conn, ServerConn::Http { .. }))
        })
        .unwrap_or_else(|| {
            let raw = key.as_str();
            raw.starts_with("http://") || raw.starts_with("https://")
        })
    }

    /// Whether `(key, source)` executes on this machine for keep-awake purposes:
    /// - the built-in local sidecar (when enabled and bound to loopback),
    /// - any server where `Server::is_local()` is `true` (sidecar and same-endpoint aliases),
    /// - any manually added direct HTTP server on a loopback host (including an independent local
    ///   `opencode serve` on another port or `127.0.0.0/8` / `[::1]` address), or
    /// - on Windows, a loopback `wsl:` plugin server (WSL suspends with the host).
    ///
    /// Remote HTTP/LAN/tailnet servers and managed/remote plugin servers (such as `ssh:<id>`
    /// loopback tunnels) return `false`.
    ///
    /// **Known limitation:** A user-managed manual SSH port forward (e.g.
    /// `ssh -L 5000:127.0.0.1:4096` added as `http://localhost:5000` or passed via
    /// `--server http://localhost:5000`) is indistinguishable from an independent local
    /// `opencode serve` because `/api/info` exposes no server-side execution-locality or machine
    /// identity field (`ServerInfo` carries only `version`, `pid`, `hostname`, `urls`, `tmp`,
    /// and `persistent_pty`). Such manual loopback tunnels are treated as local until the server
    /// exposes an execution-locality field.
    #[inline]
    fn is_local_server(key: &ServerKey, source: &Source) -> bool {
        let Source::Live { server, .. } = source else {
            return false;
        };
        if key.is_sidecar() {
            return is_local_sidecar_slot(key)
                && (server.is_local() || is_loopback_url(&server.base));
        }
        if server.is_local() {
            return true;
        }
        if is_loopback_url(&server.base) && is_direct_http_key(key) {
            return true;
        }
        #[cfg(target_os = "windows")]
        if key.as_str().starts_with("wsl:") && is_loopback_url(&server.base) {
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
            return is_local_sidecar_slot(key);
        }
        if is_direct_http_key(key) {
            let listed_loopback = crate::servers::runtime::with_runtime_listed(|listed, _| {
                listed
                    .iter()
                    .find(|entry| &entry.key == key)
                    .map(|entry| entry.server.is_local() || is_loopback_url(&entry.server.base))
            });
            return listed_loopback.unwrap_or_else(|| is_loopback_url(key.as_str()));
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
                runtime_ver: 0,
                running: (0, 0),
                starts: (0, 0),
                inboxes: (0, 0),
                requests: (0, 0),
                checkout: (0, 0),
                server_links: (0, 0),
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
            runtime_ver: crate::servers::runtime::version(),
            running,
            starts: cell(&s.queue.starts),
            inboxes,
            requests,
            checkout: cell(s.checkout.tracked()),
            server_links: cell(&s.services.server_links),
            parked_rpc: s.checkout.parked_browser_rpc_stamp(),
            browser_rpc_ver: s.kernel.slots.version(&crate::surfaces::browser::rpc::BROWSER_RPC),
        }
    }

    /// Whether `sid` has a pending human permission or form request in `requests`.
    #[inline]
    fn has_pending_request(requests: &HashSet<(String, String)>, sid: &str) -> bool {
        !requests.is_empty() && requests.iter().any(|(session, _)| session == sid)
    }

    /// Whether `running` or queued steering/compaction `inboxes` contain any session not blocked
    /// on a pending permission or form prompt in `requests`.
    ///
    /// `requests` holds pending human prompts (not in-flight RPCs), so non-empty `requests` (such
    /// as stray `"global"` MCP elicitations) never counts as active work on its own. Running
    /// background subagents carry their own session ids in `running`, so only the blocked session
    /// is excluded while its subagents keep inhibiting sleep.
    pub(crate) fn has_unblocked_session_work(
        running: &HashSet<String>,
        inboxes: &HashMap<String, Inbox>,
        requests: &HashSet<(String, String)>,
    ) -> bool {
        running.iter().any(|sid| !has_pending_request(requests, sid))
            || inboxes.iter().any(|(sid, inbox)| {
                (inbox.steering().next().is_some() || inbox.compaction.is_some())
                    && !has_pending_request(requests, sid)
            })
    }

    /// Whether `key`'s server link is in a terminal state where cached session activity must not
    /// keep the machine awake. Transient states (`Online`, `Connecting`, `Reopening`, `Suspect`,
    /// `Slow`) keep holding so brief hiccups do not drop the assertion mid-tool.
    #[inline]
    fn is_link_terminal(s: &App, key: &ServerKey) -> bool {
        matches!(
            Tracked::untracked(&s.services.server_links).state(key.as_str()),
            Link::Offline { .. } | Link::SignedOut | Link::Incompatible | Link::Intercepted { .. }
        )
    }

    fn has_active_work(s: &App, live: bool, active_local: bool) -> bool {
        if !live {
            return false;
        }
        if active_local
            && !is_link_terminal(s, s.checkout.active_untracked())
            && has_unblocked_session_work(
                Tracked::untracked(&s.running),
                Tracked::untracked(&s.inboxes),
                Tracked::untracked(&s.requests),
            )
        {
            return true;
        }
        if Tracked::untracked(&s.queue.starts)
            .has_any_matching(|key| is_key_local(s, key, active_local))
        {
            return true;
        }
        if s.checkout.has_parked_keep_awake_work_where(|key, source| {
            is_local_server(key, source) && !is_link_terminal(s, key)
        }) {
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
            && Tracked::untracked(&s.requests).is_empty()
            && !is_link_terminal(s, s.checkout.active_untracked())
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

#[cfg(not(target_arch = "wasm32"))]
pub(crate) use imp::has_unblocked_session_work;
pub use imp::{ActivityKeepAwake, on_close, poll};