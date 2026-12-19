//! Monotonic CDP event sequence barrier and bounded event-queue helpers for [`BrowserHost`].

use serde_json::Value;

use super::super::{BrowserHost, CdpEvent, MAX_QUEUED_CDP_EVENTS};

/// Retain a warm base capacity when shrinking oversized `cdp_events` rings so repeated bursts
/// do not reallocate from zero.
const CDP_EVENTS_SHRINK_THRESHOLD: usize = 128;

/// Monotonic CDP event sequence barrier preserving strict FIFO ordering between sliced
/// `CdpEvent` dispatch and `take_cdp_response` (wrap-safe and deadlock-free on ring eviction).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct CdpEventBarrier {
    pub(crate) enqueued: u64,
    pub(crate) popped: u64,
    pub(crate) dropped: u64,
}

impl CdpEventBarrier {
    #[inline]
    pub(crate) fn on_evict(&mut self) {
        self.popped = self.popped.wrapping_add(1);
        self.dropped = self.dropped.saturating_add(1);
    }

    #[inline]
    pub(crate) fn on_enqueue(&mut self) {
        self.enqueued = self.enqueued.wrapping_add(1);
    }

    #[inline]
    pub(crate) fn on_pop(&mut self, count: u64) {
        self.popped = self.popped.wrapping_add(count);
    }

    /// True while `popped < after_event_seq` in modular half-space arithmetic (safe across `u64` wrap).
    #[inline]
    pub(crate) fn is_blocked(&self, after_event_seq: u64, queue_non_empty: bool) -> bool {
        queue_non_empty && self.popped.wrapping_sub(after_event_seq) > (u64::MAX / 2)
    }
}

impl BrowserHost {
    /// High-water queue depth at which consumers drain more aggressively to prevent ring eviction.
    pub const CDP_EVENTS_HIGH_WATER: usize = MAX_QUEUED_CDP_EVENTS / 2;

    /// Current number of queued unconsumed CDP events.
    pub fn cdp_events_len(&self) -> usize {
        self.cdp_events.len()
    }

    /// Total number of oldest CDP events evicted because the bounded ring reached capacity.
    pub fn cdp_events_dropped(&self) -> u64 {
        self.cdp_barrier.dropped
    }

    /// Whether at least one stored `CdpResponse` is currently unblocked by the event barrier.
    pub fn has_ready_cdp_responses(&self) -> bool {
        let non_empty = !self.cdp_events.is_empty();
        self.cdp_responses
            .values()
            .any(|(seq, _)| !self.cdp_barrier.is_blocked(*seq, non_empty))
    }

    /// Takes `request_id`'s CDP response once all preceding `CdpEvent`s have been popped.
    /// Re-arms `message_waker` and returns `None` while held behind the sequence barrier.
    pub fn take_cdp_response(&mut self, request_id: u64) -> Option<Result<Value, Value>> {
        let blocked = self
            .cdp_responses
            .get(&request_id)
            .is_some_and(|(seq, _)| self.cdp_barrier.is_blocked(*seq, !self.cdp_events.is_empty()));
        if blocked {
            self.rearm_message_waker();
            return None;
        }
        let out = self.cdp_responses.remove(&request_id).map(|(_, res)| res);
        if out.is_some()
            && let Some(pos) = self.cdp_response_order.iter().position(|&id| id == request_id)
        {
            self.cdp_response_order.remove(pos);
        }
        out
    }

    /// Pops the oldest queued CDP event without draining the entire queue (FIFO).
    pub fn pop_cdp_event(&mut self) -> Option<CdpEvent> {
        let ev = self.cdp_events.pop_front();
        if ev.is_some() {
            self.cdp_barrier.on_pop(1);
        }
        if self.cdp_events.is_empty() && self.cdp_events.capacity() > CDP_EVENTS_SHRINK_THRESHOLD {
            self.cdp_events.shrink_to(CDP_EVENTS_SHRINK_THRESHOLD);
        }
        ev
    }

    /// Drops all queued CDP events when no RPC session is subscribed, retaining warm base capacity.
    pub fn clear_cdp_events(&mut self) {
        self.cdp_barrier.on_pop(self.cdp_events.len() as u64);
        self.cdp_events.clear();
        if self.cdp_events.capacity() > CDP_EVENTS_SHRINK_THRESHOLD {
            self.cdp_events.shrink_to(CDP_EVENTS_SHRINK_THRESHOLD);
        }
    }
}
