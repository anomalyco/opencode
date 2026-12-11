//! Bounded per-frame stream drain (`poll`) with explicit [`DrainPhase`] state machine so bursts
//! of inbox replies and peer stream events share one tight frame budget without starving either
//! lane or mixing items across server/peer switches.

use std::cell::RefCell;
use std::collections::{HashMap, HashSet, VecDeque};
use std::rc::Rc;

use opencode_kit::servers::ServerKey;
use rune::Tx;

use super::{react_heard, reply};
use crate::{App, windows};

const MAX_REPLIES: usize = 12;
const MAX_HEARD: usize = 16;
const STREAM_SLICE: std::time::Duration = std::time::Duration::from_micros(800);

/// Explicit per-server stream-drain phase so bursts of replies and SSE events share one tight
/// frame budget without starving either lane or mixing items across server/peer switches.
#[derive(Default)]
enum DrainPhase {
    #[default]
    Idle,
    /// Replies hit the slice budget before checking `peer::heard`; pull `heard` first next frame.
    HeardFirst,
    /// `peer::heard` yielded more events than fit in one frame; drain `queued` FIFO first.
    DrainingHeard {
        token: u64,
        queued: VecDeque<Rc<crate::events::Heard>>,
    },
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum DrainStop {
    Empty,
    Budget,
    Switched,
}

enum DrainEvent {
    HeardSettled {
        token: u64,
        remaining: VecDeque<Rc<crate::events::Heard>>,
        stop: DrainStop,
        more_in_peer: bool,
    },
    RepliesDeferred,
    RepliesDone {
        more_in_peer: bool,
    },
}

impl DrainPhase {
    /// Transitions to the next drain phase and returns whether to wake the next frame immediately.
    fn step(&mut self, event: DrainEvent) -> bool {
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

#[derive(Default)]
struct StreamBacklog(RefCell<HashMap<ServerKey, DrainPhase>>);

static STREAM_BACKLOG: opencode_kernel::Slot<StreamBacklog> = opencode_kernel::Slot::new();

pub(crate) fn has_backlog(s: &App, key: &ServerKey) -> bool {
    s.kernel
        .slots
        .try_untracked(&STREAM_BACKLOG)
        .is_some_and(|slot| slot.0.borrow().contains_key(key))
}

/// Approximate heap bytes retained by queued `DrainPhase::DrainingHeard` backlogs across active
/// and parked servers, deduplicating `Rc<Heard>` against `seen`.
pub(crate) fn backlog_bytes(s: &App, seen: &mut HashSet<usize>) -> usize {
    let Some(slot) = s.kernel.slots.try_untracked(&STREAM_BACKLOG) else {
        return 0;
    };
    let Ok(map) = slot.0.try_borrow() else {
        return 0;
    };
    let mut total = map
        .capacity()
        .saturating_mul(std::mem::size_of::<ServerKey>() + std::mem::size_of::<DrainPhase>() + 1);
    for phase in map.values() {
        if let DrainPhase::DrainingHeard { queued, .. } = phase {
            total = total.saturating_add(
                queued
                    .capacity()
                    .saturating_mul(std::mem::size_of::<Rc<crate::events::Heard>>()),
            );
            for h in queued {
                total = total.saturating_add(crate::events::rc_heard_bytes(h, seen));
            }
        }
    }
    total
}

struct DrainBudget {
    bounded: bool,
    motion_wanted: bool,
    deadline: rune::time::Instant,
    server_key: ServerKey,
    peer_token: u64,
    touched: bool,
    changed: bool,
    reacted: usize,
}

impl DrainBudget {
    fn over_slice(&self) -> bool {
        self.bounded && rune::time::Instant::now() >= self.deadline
    }

    fn heard_exhausted(&self) -> bool {
        self.bounded && (self.reacted >= MAX_HEARD || self.over_slice())
    }

    fn switched(&self, s: &App) -> bool {
        *crate::servers::runtime::active(s) != self.server_key
            || windows::peer::token(s) != self.peer_token
    }

    fn drain_replies(&mut self, s: &mut App, tx: &mut Tx) -> DrainStop {
        let mut replied = 0usize;
        loop {
            if self.bounded && (replied >= MAX_REPLIES || (replied >= 1 && self.over_slice())) {
                return DrainStop::Budget;
            }
            let Some(m) = s
                .inbox
                .as_ref()
                .and_then(crate::servers::runtime::InboxRx::try_recv)
            else {
                return DrainStop::Empty;
            };
            if !self.touched {
                windows::peer::touch(s);
                self.touched = true;
            }
            self.changed |= reply(s, m, tx);
            replied += 1;
            if self.switched(s) {
                return DrainStop::Switched;
            }
        }
    }

    fn drain_heard(
        &mut self,
        s: &mut App,
        tx: &mut Tx,
        queued: &mut VecDeque<Rc<crate::events::Heard>>,
    ) -> DrainStop {
        let mut need_heard_check = true;
        while let Some(h) = queued.pop_front() {
            self.changed |= react_heard(s, &h, self.motion_wanted, &mut need_heard_check, tx);
            self.reacted += 1;
            if self.switched(s) {
                return DrainStop::Switched;
            }
            if self.heard_exhausted() {
                return DrainStop::Budget;
            }
        }
        DrainStop::Empty
    }

    fn pull_and_drain_heard(
        &mut self,
        s: &mut App,
        tx: &mut Tx,
        phase: &mut DrainPhase,
    ) -> (DrainStop, bool) {
        let (heard, more_in_peer) =
            windows::peer::heard(s, self.deadline, MAX_HEARD.saturating_sub(self.reacted));
        let mut queued: VecDeque<Rc<crate::events::Heard>> = heard.into();
        let stop = self.drain_heard(s, tx, &mut queued);
        let wake = phase.step(DrainEvent::HeardSettled {
            token: self.peer_token,
            remaining: queued,
            stop,
            more_in_peer,
        });
        (stop, wake)
    }

    fn replies_then_heard(&mut self, s: &mut App, tx: &mut Tx, phase: &mut DrainPhase) -> bool {
        match self.drain_replies(s, tx) {
            DrainStop::Budget | DrainStop::Switched => phase.step(DrainEvent::RepliesDeferred),
            DrainStop::Empty if self.heard_exhausted() => phase.step(DrainEvent::RepliesDeferred),
            DrainStop::Empty => self.pull_and_drain_heard(s, tx, phase).1,
        }
    }
}

/// Takes what came in since the last poll within a shared per-frame slice budget, waking the next
/// frame immediately when more replies or stream events remain.
pub(crate) fn poll(s: &mut App, tx: &mut Tx) -> bool {
    let server_key = crate::servers::runtime::active(s).clone();
    let peer_token = windows::peer::token(s);
    let prev = s
        .kernel
        .slots
        .try_untracked(&STREAM_BACKLOG)
        .and_then(|slot| slot.0.borrow_mut().remove(&server_key))
        .unwrap_or_default();
    let mut b = DrainBudget {
        bounded: !crate::headless() || crate::harness_writes(),
        motion_wanted: crate::motion_log::wanted(),
        deadline: rune::time::Instant::now() + STREAM_SLICE,
        server_key,
        peer_token,
        touched: false,
        changed: false,
        reacted: 0,
    };
    let mut phase = DrainPhase::Idle;

    let wake_now = match prev {
        DrainPhase::DrainingHeard { token, mut queued } if token == b.peer_token => {
            let stop = b.drain_heard(s, tx, &mut queued);
            if !queued.is_empty() || stop != DrainStop::Empty {
                phase.step(DrainEvent::HeardSettled {
                    token,
                    remaining: queued,
                    stop,
                    more_in_peer: false,
                })
            } else {
                b.replies_then_heard(s, tx, &mut phase)
            }
        }
        DrainPhase::HeardFirst => {
            let (stop, heard_wake) = b.pull_and_drain_heard(s, tx, &mut phase);
            if !matches!(phase, DrainPhase::Idle) || stop != DrainStop::Empty || b.over_slice() {
                heard_wake || stop != DrainStop::Empty || b.over_slice()
            } else {
                match b.drain_replies(s, tx) {
                    DrainStop::Budget | DrainStop::Switched => {
                        phase.step(DrainEvent::RepliesDeferred)
                    }
                    DrainStop::Empty => phase.step(DrainEvent::RepliesDone {
                        more_in_peer: heard_wake,
                    }),
                }
            }
        }
        DrainPhase::Idle | DrainPhase::DrainingHeard { .. } => {
            b.replies_then_heard(s, tx, &mut phase)
        }
    };

    if !matches!(phase, DrainPhase::Idle) {
        s.kernel
            .slots
            .get_or_default_untracked(&STREAM_BACKLOG)
            .0
            .borrow_mut()
            .insert(b.server_key, phase);
    }
    if wake_now {
        tx.wake_after(std::time::Duration::ZERO);
    }
    s.poll_recent_reload(tx);
    b.changed | s.settle_picks()
}
