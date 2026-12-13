//! Pure explicit browser Client MCP connection lifecycle state machine and monotonic + wall-clock
//! drift detector (`packages/client/src/solid/connection.ts:36-38,219-240`).

#![forbid(unsafe_code)]

use std::time::Duration;

use rune_core::time::Instant;

/// Official `resumeThreshold = 20_000` (`packages/client/src/solid/connection.ts:36-38,219-240`):
/// returning visible after at least 20 s without socket activity forces a clean reconnect.
pub(super) const RESUME_IDLE_MS: u64 = 20_000;

/// Periodic wake interval on an open socket so OS sleep while the tab stays visible (firing
/// neither `online` nor `visibilitychange`) is caught via [`ClockSample::sleep_detected`].
pub(super) const SLEEP_WATCH_MS: i32 = 15_000;

/// Minimum wall-vs-monotonic divergence or excess elapsed time on a visible wake that signals OS
/// suspension rather than normal timer jitter.
pub(super) const SLEEP_JUMP_MS: u64 = 10_000;

/// Monotonic + wall-clock sample captured together so OS/mobile sleep (where `performance.now()`
/// pauses while `Date.now()` advances) measures true elapsed time while ignoring backwards jumps.
#[derive(Clone, Copy, Debug)]
pub(super) struct ClockSample {
    mono: Instant,
    wall_ms: f64,
}

impl ClockSample {
    pub(super) fn now() -> Self {
        Self { mono: Instant::now(), wall_ms: js_sys::Date::now() }
    }

    fn mono_elapsed_ms_since(self, earlier: Self) -> u64 {
        self.mono.saturating_duration_since(earlier.mono).as_millis().min(u64::MAX as u128) as u64
    }

    fn wall_elapsed_ms_since(self, earlier: Self) -> u64 {
        let delta = self.wall_ms - earlier.wall_ms;
        if delta.is_finite() { delta.max(0.0) as u64 } else { 0 }
    }

    pub(super) fn elapsed_ms_since(self, earlier: Self) -> u64 {
        self.mono_elapsed_ms_since(earlier).max(self.wall_elapsed_ms_since(earlier))
    }

    /// True when OS suspension occurred during a bounded wait of `expected_wait_ms`:
    /// - `wall - mono >= jump_ms` catches platforms where `performance.now()` pauses during sleep;
    /// - `visible && max(mono, wall) >= expected_wait_ms + jump_ms` catches platforms where
    ///   `performance.now()` also advances across sleep while ignoring hidden-tab timer throttling.
    pub(super) fn sleep_detected(self, earlier: Self, expected_wait_ms: u64, jump_ms: u64, visible: bool) -> bool {
        let mono_ms = self.mono_elapsed_ms_since(earlier);
        let wall_ms = self.wall_elapsed_ms_since(earlier);
        wall_ms.saturating_sub(mono_ms) >= jump_ms
            || (visible && mono_ms.max(wall_ms) >= expected_wait_ms.saturating_add(jump_ms))
    }
}

#[derive(Clone, Copy, Debug)]
pub(super) struct BackoffConfig {
    pub(super) reconnect_min: Duration,
    pub(super) reconnect_max: Duration,
    pub(super) unsupported_retry: Duration,
}

/// Explicit browser Client MCP connection lifecycle state machine.
/// Each variant carries only the data valid in that state.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum State {
    /// Browser reported `offline` (non-loopback server): parked with zero reconnect churn.
    Offline,
    /// Page entered `pagehide` (bfcache/unload) or `freeze`: active WebSocket and token fetch
    /// were synchronously closed/aborted and the worker is parked with zero timers until
    /// `pageshow` or `resume`.
    Suspended,
    /// Ready to start a fresh dial immediately (initial online state, after backoff, or recovery).
    DialReady { delay: Duration },
    /// Fetching a one-use ticket via `POST /api/experimental/client-mcp/token`.
    FetchingToken { delay: Duration },
    /// Connecting or serving JSON-RPC frames over the active WebSocket.
    Serving { delay: Duration, initialized: bool },
    /// Waiting out exponential backoff (or `unsupported_retry`) before the next dial.
    Backoff { wait: Duration, next_delay: Duration, unsupported: bool },
    /// Permanently closed (`ClientMcp::close`, handle dropped, or call receiver dropped).
    Closed,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Event {
    BeginTokenFetch,
    TokenFetched,
    TokenUnsupported,
    TokenFailed,
    SocketInitialized,
    SocketEnded,
    BackoffElapsed,
    WentOffline,
    CameOnline,
    BecameVisible { online: bool, idle_past_threshold: bool },
    PageHide,
    PageShow { persisted: bool, online: bool },
    Freeze,
    Resume { online: bool },
    SleepDetected,
    Shutdown,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Effect {
    None,
    /// Abort any active token fetch and wake any active socket, backoff, or parked wait.
    Interrupt,
    /// Synchronously close any active `WebSocket`, abort any active token fetch, and wake
    /// the worker so `pagehide`/`freeze` unblocks browser bfcache before event dispatch ends.
    Suspend,
}

pub(super) fn step(state: &mut State, event: Event, cfg: BackoffConfig) -> Effect {
    let (next, effect) = match (*state, event) {
        (State::Closed, _) => (State::Closed, Effect::None),
        (_, Event::Shutdown) => (State::Closed, Effect::Suspend),
        (State::Suspended, Event::PageHide | Event::Freeze) => (State::Suspended, Effect::None),
        (_, Event::PageHide | Event::Freeze) => (State::Suspended, Effect::Suspend),
        (State::Suspended, Event::PageShow { online: true, .. } | Event::Resume { online: true }) => {
            (State::DialReady { delay: cfg.reconnect_min }, Effect::Interrupt)
        }
        (State::Suspended, Event::PageShow { online: false, .. } | Event::Resume { online: false }) => {
            (State::Offline, Effect::Interrupt)
        }
        // Stay parked while in bfcache / Page Lifecycle freeze; ignore network/visibility churn.
        (State::Suspended, _) => (State::Suspended, Effect::None),
        // Ignore initial non-persisted `pageshow` when not suspended so fresh dials keep going.
        (other, Event::PageShow { persisted: false, .. }) => (other, Effect::None),
        (State::Offline, Event::PageShow { persisted: true, online: false } | Event::Resume { online: false }) => {
            (State::Offline, Effect::None)
        }
        (_, Event::PageShow { persisted: true, online: false } | Event::Resume { online: false }) => {
            (State::Offline, Effect::Interrupt)
        }
        // Recover only out of parked/backoff states so a `resume` + `pageshow(persisted: true)`
        // pair is idempotent and never interrupts a fresh dial already in progress.
        (
            State::Offline | State::Backoff { .. },
            Event::PageShow { persisted: true, online: true } | Event::Resume { online: true },
        ) => (State::DialReady { delay: cfg.reconnect_min }, Effect::Interrupt),
        (State::DialReady { delay }, Event::BeginTokenFetch) => (State::FetchingToken { delay }, Effect::None),
        (State::FetchingToken { delay }, Event::TokenFetched) => (State::Serving { delay, initialized: false }, Effect::None),
        (State::FetchingToken { delay }, Event::TokenUnsupported) => {
            (State::Backoff { wait: cfg.unsupported_retry, next_delay: delay, unsupported: true }, Effect::None)
        }
        (State::FetchingToken { delay }, Event::TokenFailed) => (
            State::Backoff { wait: delay, next_delay: delay.saturating_mul(2).min(cfg.reconnect_max), unsupported: false },
            Effect::None,
        ),
        (State::Serving { .. }, Event::SocketInitialized) => {
            (State::Serving { delay: cfg.reconnect_min, initialized: true }, Effect::None)
        }
        (State::Serving { delay, initialized }, Event::SocketEnded) => {
            let wait = if initialized { cfg.reconnect_min } else { delay };
            (State::Backoff { wait, next_delay: wait.saturating_mul(2).min(cfg.reconnect_max), unsupported: false }, Effect::None)
        }
        (State::Backoff { next_delay, .. }, Event::BackoffElapsed) => (State::DialReady { delay: next_delay }, Effect::None),
        (State::Offline, Event::WentOffline | Event::BecameVisible { online: false, .. }) => (State::Offline, Effect::None),
        (_, Event::WentOffline | Event::BecameVisible { online: false, .. }) => (State::Offline, Effect::Interrupt),
        (_, Event::CameOnline)
        | (State::Offline | State::Backoff { .. }, Event::BecameVisible { online: true, .. })
        | (
            State::FetchingToken { .. } | State::Serving { .. },
            Event::BecameVisible { online: true, idle_past_threshold: true } | Event::SleepDetected,
        ) => (State::DialReady { delay: cfg.reconnect_min }, Effect::Interrupt),
        (State::DialReady { .. }, Event::BecameVisible { online: true, .. }) => {
            (State::DialReady { delay: cfg.reconnect_min }, Effect::None)
        }
        (other, _) => (other, Effect::None),
    };
    *state = next;
    effect
}

/// WebSocket lifecycle from the page's event listeners (`onopen`, `onclose`, `onerror`).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(super) enum SocketState {
    #[default]
    Connecting,
    Open,
    Failed,
    Closed,
}

pub(super) enum SocketEvent {
    Open,
    Close,
    Message(String),
}
