//! Explicit idle-collection, MCP readiness, write, poller interest, and read-budget state machines
//! for the shared native MCP reactor.

use std::time::Duration;

use rune_core::time::Instant;

/// Idle grace period before the shared `opencode-mcp-rune` thread drains its thread-local heap.
const IDLE_COLLECT_DELAY: Duration = Duration::from_secs(2);
/// Minimum interval between consecutive `rune_core::task::idle()` runs on `opencode-mcp-rune`.
const IDLE_COLLECT_MIN_GAP: Duration = Duration::from_secs(30);
/// Floor below which a remaining cooling delay collects immediately so millisecond-resolution
/// OS wait APIs cannot round a sub-millisecond timeout down to `0` and spin.
const MIN_WAIT_SLICE: Duration = Duration::from_millis(1);

/// Explicit idle-heap collection state machine for the shared `opencode-mcp-rune` reactor thread
/// (`2 s` quiet grace, `30 s` minimum cooldown, zero extra wakeups once `Clean`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum McpIdle {
    Clean { last: Option<Instant> },
    Dirty { last: Option<Instant> },
    Cooling { last: Option<Instant>, deadline: Instant },
}

pub(super) enum McpIdleEvent { Worked, Quiet { now: Instant } }
pub(super) enum McpIdleStep { Wait(Duration), Collect, Park }

pub(super) fn step_mcp_idle(state: &mut McpIdle, event: McpIdleEvent) -> McpIdleStep {
    match (*state, event) {
        (McpIdle::Clean { last } | McpIdle::Dirty { last } | McpIdle::Cooling { last, .. }, McpIdleEvent::Worked) => {
            *state = McpIdle::Dirty { last };
            McpIdleStep::Park
        }
        (McpIdle::Dirty { last }, McpIdleEvent::Quiet { now }) => {
            let quiet = now + IDLE_COLLECT_DELAY;
            let deadline = last.map_or(quiet, |prev| (prev + IDLE_COLLECT_MIN_GAP).max(quiet));
            *state = McpIdle::Cooling { last, deadline };
            McpIdleStep::Wait(deadline.saturating_duration_since(now))
        }
        (McpIdle::Cooling { deadline, .. }, McpIdleEvent::Quiet { now }) => match deadline.checked_duration_since(now) {
            Some(rem) if rem >= MIN_WAIT_SLICE => McpIdleStep::Wait(rem),
            _ => {
                *state = McpIdle::Clean { last: Some(now) };
                McpIdleStep::Collect
            }
        },
        (McpIdle::Clean { .. }, McpIdleEvent::Quiet { .. }) => McpIdleStep::Park,
    }
}

pub(super) fn mark_worked(idle: &mut McpIdle) {
    let _ = step_mcp_idle(idle, McpIdleEvent::Worked);
}

/// Explicit MCP handshake and flush-gated readiness state for an open native connection.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum ReadyState {
    Handshaking { initialized: bool },
    FlushingTools { initialized: bool, listed_gen: u64 },
    Ready { initialized: bool },
}

impl ReadyState {
    fn initialized_mut(&mut self) -> &mut bool {
        match self {
            Self::Handshaking { initialized }
            | Self::FlushingTools { initialized, .. }
            | Self::Ready { initialized } => initialized,
        }
    }

    pub(super) fn initialized(mut self) -> bool { *self.initialized_mut() }
    pub(super) fn on_initialized(&mut self) { *self.initialized_mut() = true; }
    pub(super) fn on_tools_queued(&mut self, listed_gen: u64) { *self = Self::FlushingTools { initialized: self.initialized(), listed_gen }; }
    pub(super) fn on_tools_flushed(&mut self) { *self = Self::Ready { initialized: self.initialized() }; }

    /// Fires once queued outbound bytes flush; returns `Some(listed_gen)` for deferred `mark_ready`.
    pub(super) fn on_write_idle(&mut self) -> Option<u64> {
        let Self::FlushingTools { initialized, listed_gen } = *self else { return None };
        *self = Self::Ready { initialized };
        Some(listed_gen)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum WriteState { Idle, WantWrite }

/// Explicit per-connection OS poller arming state (`polling` uses oneshot interest by default).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum ArmedInterest { Disarmed, Readable, ReadWrite }

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum ReadBudget { Drained, Continue }

pub(super) enum ConnExit { HandleClosed, ReceiverDropped, SocketClosed }
