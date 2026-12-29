//! Explicit idle-collection, per-socket deadline, TLS write, poller interest, and read-budget
//! state machines for the shared SSE reactor.

use std::time::Duration;

use rune_core::time::Instant;

use super::MIN_WAIT_SLICE;
use crate::wire_error::WireError;

/// Idle grace period before the shared `opencode-events-rune` thread drains its thread-local heap.
const IDLE_COLLECT_DELAY: Duration = Duration::from_secs(2);
/// Minimum interval between consecutive `rune_core::task::idle()` runs on `opencode-events-rune`.
const IDLE_COLLECT_MIN_GAP: Duration = Duration::from_secs(30);

/// Explicit idle-heap collection state machine for `opencode-events-rune`
/// (`2 s` quiet grace, `30 s` minimum cooldown, zero extra wakeups once `Clean`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum SseIdle {
    Clean { last: Option<Instant> },
    Dirty { last: Option<Instant> },
    Cooling { last: Option<Instant>, deadline: Instant },
}

pub(super) enum SseIdleEvent { Worked, Quiet { now: Instant } }
pub(super) enum SseIdleStep { Wait(Duration), Collect, Park }

pub(super) fn step_sse_idle(state: &mut SseIdle, event: SseIdleEvent) -> SseIdleStep {
    match (*state, event) {
        (SseIdle::Clean { last } | SseIdle::Dirty { last } | SseIdle::Cooling { last, .. }, SseIdleEvent::Worked) => {
            *state = SseIdle::Dirty { last };
            SseIdleStep::Park
        }
        (SseIdle::Dirty { last }, SseIdleEvent::Quiet { now }) => {
            let quiet = now + IDLE_COLLECT_DELAY;
            let deadline = last.map_or(quiet, |prev| (prev + IDLE_COLLECT_MIN_GAP).max(quiet));
            *state = SseIdle::Cooling { last, deadline };
            SseIdleStep::Wait(deadline.saturating_duration_since(now))
        }
        (SseIdle::Cooling { deadline, .. }, SseIdleEvent::Quiet { now }) => match deadline.checked_duration_since(now) {
            Some(rem) if rem >= MIN_WAIT_SLICE => SseIdleStep::Wait(rem),
            _ => {
                *state = SseIdle::Clean { last: Some(now) };
                SseIdleStep::Collect
            }
        },
        (SseIdle::Clean { .. }, SseIdleEvent::Quiet { .. }) => SseIdleStep::Park,
    }
}

/// Explicit per-socket SSE deadline phase (`packages/client/src/solid/connection.ts:32,81-109`):
/// `AwaitingConnected` clamps the total handshake window to `CONNECT_TIMEOUT` (2 s) even if
/// comments or heartbeats arrive; `Open` resets the idle deadline (`EVENTS_IDLE`, 45 s) on any
/// received decoded body bytes (`packages/client/src/solid/connection.ts:84-91`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum SseSocketState {
    AwaitingConnected { deadline: Instant },
    Open { last_heard: Instant, idle_limit: Duration },
}

pub(super) enum SseSocketEvent {
    BytesHeard { now: Instant },
    Connected { now: Instant, idle_limit: Duration },
    Tick { now: Instant },
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum SseSocketEffect { Continue, TimedOut }

impl SseSocketState {
    pub(super) fn deadline(self) -> Instant {
        match self {
            Self::AwaitingConnected { deadline } => deadline,
            Self::Open { last_heard, idle_limit } => last_heard + idle_limit,
        }
    }

    pub(super) fn step(&mut self, event: SseSocketEvent) -> SseSocketEffect {
        match (*self, event) {
            (Self::AwaitingConnected { deadline }, SseSocketEvent::BytesHeard { now }) => {
                if now >= deadline { SseSocketEffect::TimedOut } else { SseSocketEffect::Continue }
            }
            (Self::Open { idle_limit, .. }, SseSocketEvent::BytesHeard { now }) => {
                *self = Self::Open { last_heard: now, idle_limit };
                SseSocketEffect::Continue
            }
            (Self::AwaitingConnected { .. } | Self::Open { .. }, SseSocketEvent::Connected { now, idle_limit }) => {
                *self = Self::Open { last_heard: now, idle_limit };
                SseSocketEffect::Continue
            }
            (state, SseSocketEvent::Tick { now }) => {
                if now >= state.deadline() { SseSocketEffect::TimedOut } else { SseSocketEffect::Continue }
            }
        }
    }
}

/// Whether the underlying TLS stream has encrypted records waiting to flush (`rustls::wants_write`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum TlsWriteState { Idle, WantWrite }

/// Explicit per-socket OS poller arming state (`polling` uses oneshot interest by default).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum ArmedInterest { Disarmed, Readable, ReadWrite }

/// Explicit per-turn read progress budget so one busy stream never starves sibling sockets.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum ReadBudget { Drained, Continue }

pub(super) enum SseExit { Closed, Failed(WireError) }
