//! Pure frame-shared stream-drain slice budget and per-server drain-phase state machines.
//!
//! Bursts of inbox replies and peer stream events share one tight `800 µs` budget across the
//! active server, all parked servers, and same-frame multi-polls (`pollCount = 2` on input frames)
//! without starving any lane or server.

use std::collections::VecDeque;
use std::time::Duration;

use rune::time::Instant;

pub const MAX_REPLIES: usize = 12;
pub const MAX_HEARD: usize = 16;
pub const OFFSCREEN_MAX_HEARD: usize = 256;
pub const STREAM_SLICE: Duration = Duration::from_micros(800);
pub const OFFSCREEN_SLICE: Duration = Duration::from_millis(4);

/// Explicit frame-shared stream-drain slice state across the active server (`tick.stream`),
/// all parked `.per_server(...)` drains (`servers.background`), and same-frame multi-polls
/// (distinguished by `frame_clock_bits = now.to_bits()`).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum StreamSliceState {
    /// Outside `tick::poll` or before any frame has begun.
    #[default]
    Idle,
    /// Active within the current frame (`frame_clock_bits`), tracking cumulative stream-drain time
    /// (`spent`, excluding unrelated scheduler stages) and total items applied (`items_applied`)
    /// so the window guarantees `>= 1` item of forward progress per frame while sharing one
    /// `800 µs` soft slice budget across servers and same-frame re-polls.
    Active {
        frame_clock_bits: u64,
        budget: Duration,
        spent: Duration,
        items_applied: usize,
    },
}

impl StreamSliceState {
    /// True when the active frame slice has already applied at least one item and spent its budget.
    pub fn is_exhausted(self) -> bool {
        matches!(
            self,
            Self::Active { budget, spent, items_applied, .. } if items_applied >= 1 && spent >= budget
        )
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum StreamSliceEvent {
    BeginFrame { frame_clock_bits: u64 },
    Enter { now: Instant, slice: Duration },
    Leave { elapsed: Duration, items_applied: usize },
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum StreamSliceEffect {
    None,
    Budget {
        deadline: Instant,
        items_applied: usize,
    },
}

pub fn step_stream_slice(state: &mut StreamSliceState, event: StreamSliceEvent) -> StreamSliceEffect {
    match event {
        StreamSliceEvent::BeginFrame { frame_clock_bits } => {
            let same_frame = matches!(
                *state,
                StreamSliceState::Active { frame_clock_bits: prev, .. } if prev == frame_clock_bits
            );
            if !same_frame {
                *state = StreamSliceState::Active {
                    frame_clock_bits,
                    budget: STREAM_SLICE,
                    spent: Duration::ZERO,
                    items_applied: 0,
                };
            }
            StreamSliceEffect::None
        }
        StreamSliceEvent::Enter { now, slice } => {
            let (frame_clock_bits, budget, spent, items_applied) = match *state {
                StreamSliceState::Idle => (0, slice, Duration::ZERO, 0),
                StreamSliceState::Active {
                    frame_clock_bits,
                    budget,
                    spent,
                    items_applied,
                } => (frame_clock_bits, budget.max(slice), spent, items_applied),
            };
            *state = StreamSliceState::Active {
                frame_clock_bits,
                budget,
                spent,
                items_applied,
            };
            let remaining = budget.saturating_sub(spent);
            StreamSliceEffect::Budget {
                deadline: now + remaining,
                items_applied,
            }
        }
        StreamSliceEvent::Leave {
            elapsed,
            items_applied,
        } => {
            let (frame_clock_bits, budget, prev_spent) = match *state {
                StreamSliceState::Idle => (0, STREAM_SLICE, Duration::ZERO),
                StreamSliceState::Active {
                    frame_clock_bits,
                    budget,
                    spent,
                    ..
                } => (frame_clock_bits, budget, spent),
            };
            *state = StreamSliceState::Active {
                frame_clock_bits,
                budget,
                spent: prev_spent.saturating_add(elapsed),
                items_applied,
            };
            StreamSliceEffect::None
        }
    }
}

/// Explicit per-server stream-drain phase so bursts of replies and SSE events share one tight
/// frame budget without starving either lane or mixing items across server/peer switches.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum DrainPhase<H> {
    Idle,
    /// Replies hit the slice budget before checking `peer::heard`; pull `heard` first next frame.
    HeardFirst,
    /// `peer::heard` yielded more events than fit in one frame; drain `queued` FIFO first.
    DrainingHeard {
        token: u64,
        queued: VecDeque<H>,
    },
}

impl<H> Default for DrainPhase<H> {
    fn default() -> Self {
        Self::Idle
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DrainStop {
    Empty,
    Budget,
    Switched,
}

pub enum DrainEvent<H> {
    HeardSettled {
        token: u64,
        remaining: VecDeque<H>,
        stop: DrainStop,
        more_in_peer: bool,
    },
    RepliesDeferred,
    RepliesDone {
        more_in_peer: bool,
    },
}

impl<H> DrainPhase<H> {
    /// Returns `(has_pending_phase, queued_heard_count)`.
    pub fn stats(&self) -> (bool, usize) {
        match self {
            Self::Idle => (false, 0),
            Self::HeardFirst => (true, 0),
            Self::DrainingHeard { queued, .. } => (true, queued.len()),
        }
    }

    /// Transitions to the next drain phase and returns whether to wake the next frame immediately.
    pub fn step(&mut self, event: DrainEvent<H>) -> bool {
        match event {
            DrainEvent::HeardSettled {
                token,
                remaining,
                stop,
                more_in_peer,
            } => {
                if !remaining.is_empty() {
                    *self = Self::DrainingHeard {
                        token,
                        queued: remaining,
                    };
                    true
                } else {
                    *self = Self::Idle;
                    more_in_peer || stop != DrainStop::Empty
                }
            }
            DrainEvent::RepliesDeferred => {
                *self = Self::HeardFirst;
                true
            }
            DrainEvent::RepliesDone { more_in_peer } => {
                *self = Self::Idle;
                more_in_peer
            }
        }
    }
}
